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
        // into a private context.
        let html = if incognito {
            newtab_html(
                &Store::load(&PathBuf::from("")),
                self.theme,
                &HashMap::new(),
                true,
            )
        } else {
            newtab_html(&self.store, self.theme, &self.favicons, false)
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
        for tab in &self.tabs {
            if tab.is_newtab
                && !tab.is_settings
                && !tab.is_incognito
                && let Some(view) = &tab.view
            {
                let _ = view.evaluate_script(&format!(
                    "if(window.rbTopRender)window.rbTopRender({payload});"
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
                .map(|b| serde_json::json!({"t": b.title, "u": b.url}))
                .collect();
            let history: Vec<serde_json::Value> = self
                .store
                .history
                .iter()
                .rev()
                .take(50)
                .map(|h| serde_json::json!({"t": h.title, "u": h.url}))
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
) -> String {
    let (bookmarks, tops, shortcuts) = newtab_payload(store, favicons, incognito);
    let mut html = String::from("<!doctype html><html lang=\"en\" data-theme=\"");
    html.push_str(theme);
    html.push_str("\"><head><meta charset=\"utf-8\">");
    html.push_str(NEWTAB_CSS);
    html.push_str("</head><body>");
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
    html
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
        .map(|b| serde_json::json!({"t": b.title, "u": b.url}))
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

const PAGE_SCRIPT: &str = r###"try{
window.__rbAdblockActive=true;
var rbEmpty=0,rbFavDone='',rbThemeName='light',rbYtCount=0,rbJsErr=0,rbJsErrLast=0,rbPageLast='';
function rbYtStrip(){try{rbYtCount++;window.ipc.postMessage('ytstrip\t'+rbYtCount);}catch(e){}}
window.rbSetTheme=function(n){rbThemeName=n;var ov=document.getElementById('rb-error');if(ov){ov.style.background=(n==='dark')?'#171410':'#fffdf8';ov.style.color=(n==='dark')?'#f2ead9':'#201a15';}};
function rbFavExtract(){try{
if(!(location.href.indexOf('http')===0))return;
var links=document.querySelectorAll('link[rel~="icon"],link[rel="apple-touch-icon"],link[rel="apple-touch-icon-precomposed"]');
for(var i=0;i<links.length;i++){var h=links[i].href||'';if(h.indexOf('data:image/')===0&&h.length<700000){window.ipc.postMessage('fav\t'+h);return;}}
var urls=[];
for(var j=0;j<links.length;j++){var u=links[j].href||'';if(u&&u.indexOf('http')===0&&urls.indexOf(u)<0)urls.push(u);}
var def=location.origin+'/favicon.ico';if(urls.indexOf(def)<0)urls.push(def);
window.ipc.postMessage('favcandidates\t'+JSON.stringify(urls.slice(0,4)));
}catch(e){}}
setInterval(function(){try{
var loc=location.href||'';var ttl=document.title||'';var pk=loc+'\n'+ttl;
if(pk!==rbPageLast){rbPageLast=pk;window.ipc.postMessage('page\t'+JSON.stringify({u:loc,t:ttl}));}
rbCosmeticRequest();if(document.readyState==='complete'&&loc!==rbCosInitFor){rbCosInitFor=loc;rbCosmeticSweep();}
if(document.readyState==='complete'&&loc!==rbFavDone){rbFavDone=loc;window.__rbNoFav=false;rbFavExtract();}
var ov=document.getElementById('rb-error');
if(loc.indexOf('http')===0&&document.body&&document.body.children.length===0){rbEmpty++;if(rbEmpty>=10&&!ov&&document.readyState==='complete'){var dark=(rbThemeName==='dark');var d=document.createElement('div');d.id='rb-error';d.style.cssText='position:fixed;inset:0;background:'+(dark?'#171410':'#fffdf8')+';color:'+(dark?'#f2ead9':'#201a15')+';font-family:Segoe UI,system-ui,sans-serif;display:flex;flex-direction:column;align-items:center;justify-content:center;z-index:2147483647;text-align:center;padding:24px';var h=document.createElement('h2');h.textContent='Cannot reach this page';d.appendChild(h);var p=document.createElement('p');p.textContent=loc;d.appendChild(p);var b=document.createElement('button');b.textContent='Retry';b.style.cssText='padding:10px 22px;border-radius:20px;border:none;background:'+(dark?'#ff8a3d':'#c14e08')+';color:'+(dark?'#2a1503':'#ffffff')+';font-size:15px;cursor:pointer';b.onclick=function(){location.reload();};d.appendChild(b);document.body.appendChild(d);}}else{rbEmpty=0;if(ov)ov.remove();}
}catch(e){}},700);
window.addEventListener('keydown',function(e){try{if(!e.ctrlKey||e.altKey)return;var k=(e.key||'').toLowerCase();var m=null;if(k==='t')m='newtab';else if(k==='w')m='closetab';else if(k==='l')m='focusaddr';else if(k==='f')m='find';else if(k==='n'&&e.shiftKey)m='incognito';else if(k==='tab')m=e.shiftKey?'cycleprev':'cyclenext';if(m){e.preventDefault();window.ipc.postMessage('key\t'+m);}}catch(err){}});
var rbMediaLast='';function rbMediaScan(){try{
var els=document.querySelectorAll('audio,video'),playing=false,muted=true,vol=100,first=true;
for(var i=0;i<els.length;i++){var e=els[i];if(!e.paused&&!e.ended){if(first){muted=!!e.muted||e.volume===0;vol=Math.round(e.volume*100);first=false;}playing=true;}}
var title='';try{var md=window.navigator&&navigator.mediaSession&&navigator.mediaSession.metadata;if(md&&md.title)title=String(md.title);}catch(x){}
var s=JSON.stringify({p:playing?1:0,m:muted?1:0,v:vol,t:title});
if(s!==rbMediaLast){rbMediaLast=s;window.ipc.postMessage('media\t'+s);}
}catch(e){}}
document.addEventListener('mousedown',function(){try{window.ipc.postMessage('paneloutside');}catch(e){}},true);
try{var rbMoT=0;var rbMo=new MutationObserver(function(){try{if(rbMoT)clearTimeout(rbMoT);rbMoT=setTimeout(rbMediaScan,400);}catch(e){}});var rbObs=function(){try{rbMo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}};if(document.documentElement)rbObs();else document.addEventListener('DOMContentLoaded',rbObs);}catch(e){}
['play','pause','volumechange','ended'].forEach(function(n){document.addEventListener(n,function(){rbMediaScan();},true);});
setInterval(rbMediaScan,1000);
// Diagnostics only: count page script exceptions (message content
// is never collected). Resource-load failures are NOT counted here:
// whether a request was blocked is decided and recorded in Rust.
window.addEventListener('error',function(){try{rbJsErr++;var now=Date.now();if(now-rbJsErrLast>2000){rbJsErrLast=now;window.ipc.postMessage('jserr\t'+rbJsErr);}}catch(e){}});
window.__rbApplyCosmeticCss=function(css,forUrl){try{
if(forUrl&&location.href!==forUrl)return;
var st=document.getElementById('rb-cosmetic');
if(!css){if(st)st.remove();return;}
var apply=function(){try{var el=document.getElementById('rb-cosmetic');if(!el){el=document.createElement('style');el.id='rb-cosmetic';(document.head||document.documentElement).appendChild(el);}if(el.textContent!==css)el.textContent=css;}catch(e){}};
if(document.head)apply();else{var rbCo=new MutationObserver(function(){if(document.head){rbCo.disconnect();apply();}});try{rbCo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}document.addEventListener('DOMContentLoaded',function(){apply();},{once:true});}
}catch(e){}};
var rbCosUrl='',rbCosInitFor='',rbSweepKey='',rbSweepTimer=0,rbSweepLast=0;
function rbCosmeticRequest(){try{var loc=location.href||'';if(loc.indexOf('http')!==0||loc===rbCosUrl)return;rbCosUrl=loc;rbSweepKey='';window.ipc.postMessage('cosmetic\t'+loc);}catch(e){}}
function rbCosmeticSweep(){try{
var loc=location.href||'';if(loc.indexOf('http')!==0||!window.__rbAdblockActive||document.readyState!=='complete')return;var rbNow=Date.now();if(rbNow-rbSweepLast<2000)return;rbSweepLast=rbNow;
var els=document.querySelectorAll('*');if(!els.length)return;
var cs={},is2={},n=0;
for(var i=0;i<els.length&&n<6000;i++){var e=els[i];n++;try{if(e.className&&typeof e.className==='string'){var parts=e.className.split(/\s+/);for(var j=0;j<parts.length;j++){if(parts[j])cs[parts[j]]=1;}}}catch(x){}try{if(e.id)is2[e.id]=1;}catch(x){}}
var c=Object.keys(cs).slice(0,2048),d=Object.keys(is2).slice(0,2048);
var key=loc+'\n'+c.join(' ')+'\n'+d.join(' ');
if(key===rbSweepKey)return;rbSweepKey=key;
window.ipc.postMessage('cosmeticsweep\t'+JSON.stringify({u:loc,c:c,i:d}));
}catch(e){}}
function rbCosmeticSweepSoon(){try{if(rbSweepTimer)clearTimeout(rbSweepTimer);rbSweepTimer=setTimeout(rbCosmeticSweep,600);}catch(e){}}
try{var rbCosMo=new MutationObserver(function(){rbCosmeticSweepSoon();});var rbCosObs=function(){try{rbCosMo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}};if(document.documentElement)rbCosObs();else document.addEventListener('DOMContentLoaded',rbCosObs,{once:true});}catch(e){}
rbCosmeticRequest();
try{if(/(^|\.)youtube\.com$/.test(location.hostname)){
try{Object.defineProperty(window,'ytInitialPlayerResponse',{configurable:true,get:function(){return this.__rbYtResp;},set:function(v){try{if(window.__rbAdblockActive&&v&&v.adPlacements){delete v.adPlacements;rbYtStrip();}}catch(e){}this.__rbYtResp=v;}});}catch(e){}
var rbOrigFetch=window.fetch;
if(rbOrigFetch){window.fetch=function(){var a=arguments,u='';try{u=String((a[0]&&a[0].url)||a[0]||'');}catch(e){}
var p=rbOrigFetch.apply(this,a);
if(window.__rbAdblockActive&&u.indexOf('/youtubei/')>=0){return p.then(function(res){try{return res.clone().json().then(function(j){try{if(j&&j.adPlacements){delete j.adPlacements;rbYtStrip();return new Response(JSON.stringify(j),{status:res.status,headers:{'Content-Type':'application/json'}});}}catch(e){}return res;},function(){return res;});}catch(e){return res;}});}
return p;};}
try{var rbXhrOpen=XMLHttpRequest.prototype.open,rbXhrSend=XMLHttpRequest.prototype.send;
XMLHttpRequest.prototype.open=function(m,u){try{this.__rbUrl=String(u||'');}catch(e){}return rbXhrOpen.apply(this,arguments);};
XMLHttpRequest.prototype.send=function(){var self=this;try{if(window.__rbAdblockActive&&self.__rbUrl&&self.__rbUrl.indexOf('/youtubei/')>=0&&(self.responseType===''||self.responseType==='text')){self.addEventListener('load',function(){try{var t=self.responseText;if(t&&t.indexOf('adPlacements')>=0){var j=JSON.parse(t);if(j&&j.adPlacements){delete j.adPlacements;rbYtStrip();var txt=JSON.stringify(j);Object.defineProperty(self,'responseText',{configurable:true,get:function(){return txt;}});}}}catch(e){}});}}catch(e){}return rbXhrSend.apply(this,arguments);};}
catch(e){}
}}catch(e){}
var rbWheelAcc=0,rbWheelTimer=0;
document.addEventListener('wheel',function(e){try{if(!e.ctrlKey)return;e.preventDefault();rbWheelAcc+=e.deltaY;if(rbWheelTimer)clearTimeout(rbWheelTimer);rbWheelTimer=setTimeout(function(){var a=rbWheelAcc;rbWheelAcc=0;if(a<=-40)window.ipc.postMessage('key\tzoomin');else if(a>=40)window.ipc.postMessage('key\tzoomout');},120);}catch(x){}},{capture:true,passive:false});
}catch(e){}"###;

const NEWTAB_CSS: &str = r###"<style>:root{--nt-bg:#f6f2ea;--nt-fg:#201a15;--nt-dim:#6b6259;--nt-border:#e3dccd;--nt-hover:#f3eee3;--nt-card:#fffdf8;--nt-accent:#c14e08;--nt-accent-h:#a03f06;--nt-accent-a:#8a3605;--nt-accent-fg:#ffffff;--nt-focus:#c14e08;--nt-ring:rgba(193,78,8,.22)}html[data-theme="dark"]{--nt-bg:#16130f;--nt-fg:#f2ead9;--nt-dim:#b3a893;--nt-border:#3d362c;--nt-hover:#2e2822;--nt-card:#262019;--nt-accent:#ff8a3d;--nt-accent-h:#ffa05e;--nt-accent-a:#ff8a3d;--nt-accent-fg:#2a1503;--nt-focus:#ff8a3d;--nt-ring:rgba(255,138,61,.28)}
body{margin:0;font-family:'Segoe UI',system-ui,sans-serif;background:var(--nt-bg);color:var(--nt-fg);display:flex;flex-direction:column;align-items:center;padding:11vh 16px 48px;box-sizing:border-box;min-height:100vh;transition:background-color .2s ease-out,color .2s ease-out}
h1{font-size:44px;font-weight:600;letter-spacing:-.02em;margin:0 0 4px}
.sub{color:var(--nt-dim);margin-bottom:26px;font-size:14px}
.logo{width:104px;height:104px;object-fit:contain;margin-bottom:2px;animation:markIn .22s ease-out both}
form{position:relative;display:flex;width:min(640px,84vw)}
input#q{flex:1;height:48px;border-radius:24px;border:1px solid var(--nt-border);padding:0 20px;font-size:16px;font-family:inherit;outline:none;background:transparent;color:var(--nt-fg);transition:border-color .12s ease-out,box-shadow .12s ease-out,background-color .12s ease-out}
input#q:focus{border-color:var(--nt-focus);background:var(--nt-card);box-shadow:0 1px 6px rgba(32,33,36,.18)}
button.go{margin-left:10px;height:48px;padding:0 22px;border-radius:24px;border:none;background:var(--nt-accent);color:var(--nt-accent-fg);font-size:15px;font-family:inherit;cursor:pointer;transition:background-color .12s ease-out,transform .15s ease-out}
button.go:hover{background:var(--nt-accent-h)}
button.go:active{background:var(--nt-accent-a);transform:scale(.96)}
#suggest{position:absolute;left:0;right:0;top:calc(100% + 8px);background:var(--nt-card);border:1px solid var(--nt-border);border-radius:14px;box-shadow:0 12px 32px rgba(58,42,20,.16);padding:6px;z-index:20;max-height:330px;overflow-y:auto;box-sizing:border-box;text-align:left}
.sugg{display:flex;align-items:center;gap:10px;width:100%;border:none;background:transparent;padding:7px 9px;border-radius:9px;cursor:pointer;font-size:13px;color:var(--nt-fg);font-family:inherit;text-align:left}
.sugg:hover{background:var(--nt-hover)}
.sugg.sel{background:var(--nt-hover)}
.sugg .sgt{flex:0 1 auto;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.sugg .sgu{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--nt-dim)}
.sect{font-size:11px;font-weight:600;letter-spacing:.09em;text-transform:uppercase;color:var(--nt-dim);width:min(860px,92vw);margin:28px 0 10px;text-align:left}
#tops{display:grid;grid-template-columns:repeat(auto-fill,minmax(104px,1fr));gap:10px;width:min(860px,92vw)}
.tilewrap{position:relative;min-width:0}
.tile{display:flex;flex-direction:column;align-items:center;gap:9px;width:100%;padding:14px 6px 11px;border:1px solid transparent;border-radius:16px;background:transparent;color:var(--nt-fg);font-family:inherit;cursor:pointer;transition:background-color .13s ease-out,border-color .13s ease-out,box-shadow .13s ease-out,transform .13s ease-out;animation:markIn .22s ease-out both}
.tile:hover{background:var(--nt-card);border-color:var(--nt-border);box-shadow:0 2px 10px rgba(58,42,20,.09)}
.tile:active{transform:scale(.965)}
.tile.dragging{opacity:.45}
.tilewrap.drop .tile{border-color:var(--nt-focus);box-shadow:inset 0 0 0 2px var(--nt-focus)}
.tile .ico{width:42px;height:42px;border-radius:13px;background:var(--nt-card);border:1px solid var(--nt-border);display:flex;align-items:center;justify-content:center;font-size:17px;font-weight:600;box-sizing:border-box;pointer-events:none;overflow:hidden}
img.ico{object-fit:contain;padding:8px}
.ico.ph{background:hsl(var(--h),45%,91%);color:hsl(var(--h),55%,32%)}
html[data-theme="dark"] .ico.ph{background:hsl(var(--h),30%,23%);color:hsl(var(--h),62%,78%)}
.tile .lbl{font-size:12px;line-height:1.2;max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;pointer-events:none}
.tile-add{color:var(--nt-dim)}
.tile-add .ico{border-style:dashed;color:var(--nt-dim);font-size:22px;line-height:1}
.kebab{position:absolute;top:2px;right:2px;width:22px;height:22px;border-radius:7px;background:var(--nt-card);border:1px solid var(--nt-border);color:var(--nt-dim);font-size:14px;line-height:1;cursor:pointer;opacity:0;transition:opacity .12s ease-out,background-color .12s ease-out;padding:0}
.tilewrap:hover .kebab,.tilewrap:focus-within .kebab,.kebab[aria-expanded="true"]{opacity:1}
.kebab:hover{background:var(--nt-hover);color:var(--nt-fg)}
.tmenu{position:absolute;top:26px;right:2px;z-index:30;min-width:136px;background:var(--nt-card);border:1px solid var(--nt-border);border-radius:11px;box-shadow:0 12px 30px rgba(58,42,20,.18);padding:5px}
.tmi{display:block;width:100%;border:none;background:transparent;color:var(--nt-fg);font-family:inherit;font-size:12.5px;text-align:left;padding:7px 9px;border-radius:7px;cursor:pointer}
.tmi:hover:not(:disabled){background:var(--nt-hover)}
.tmi:disabled{opacity:.4;cursor:default}
.tmi.danger{color:#b3261e}
html[data-theme="dark"] .tmi.danger{color:#f28b82}
#marks,#recent{display:flex;flex-wrap:wrap;gap:8px;justify-content:center;width:min(860px,92vw)}
.mark{display:inline-flex;align-items:center;gap:7px;border:1px solid var(--nt-border);background:var(--nt-card);box-shadow:0 1px 3px rgba(58,42,20,.08);border-radius:14px;padding:7px 14px;font-size:12.5px;font-family:inherit;cursor:pointer;color:var(--nt-fg);transition:background-color .12s ease-out,border-color .12s ease-out,transform .15s ease-out;animation:markIn .22s ease-out both}
.mark:hover{background:var(--nt-hover)}
.mark:active{transform:scale(.96)}
.chipico{width:14px;height:14px;border-radius:3px;object-fit:contain}
.modal{position:fixed;inset:0;background:rgba(20,14,8,.42);display:flex;align-items:center;justify-content:center;z-index:60;padding:20px;animation:fadeIn .14s ease-out}
.modal[hidden]{display:none}
.mcard{width:min(420px,92vw);background:var(--nt-card);border:1px solid var(--nt-border);border-radius:18px;box-shadow:0 30px 70px rgba(30,20,10,.35);padding:22px 22px 18px;box-sizing:border-box;text-align:left;animation:pop .18s ease-out}
.mcard h3{margin:0 0 14px;font-size:17px}
.mlabel{display:block;font-size:12px;font-weight:600;color:var(--nt-dim);margin:0 0 6px}
.minput{width:100%;height:40px;border-radius:10px;border:1px solid var(--nt-border);background:var(--nt-bg);color:var(--nt-fg);font:inherit;font-size:14px;padding:0 12px;box-sizing:border-box;outline:none;margin-bottom:12px}
.minput:focus{border-color:var(--nt-focus);box-shadow:0 0 0 3px var(--nt-ring)}
.err{color:#b3261e;font-size:12.5px;margin:0 0 10px}
html[data-theme="dark"] .err{color:#f28b82}
.mactions{display:flex;justify-content:flex-end;gap:8px;margin-top:4px}
.mbtn{height:36px;padding:0 16px;border-radius:10px;border:1px solid var(--nt-border);background:transparent;color:var(--nt-fg);font:inherit;font-size:13px;cursor:pointer}
.mbtn:hover{background:var(--nt-hover)}
.mbtn.primary{background:var(--nt-accent);border-color:var(--nt-accent);color:var(--nt-accent-fg);font-weight:600}
.mbtn.primary:hover{background:var(--nt-accent-h)}
#toast{position:fixed;left:50%;bottom:28px;transform:translateX(-50%);display:flex;align-items:center;gap:14px;background:var(--nt-fg);color:var(--nt-bg);padding:10px 16px;border-radius:12px;font-size:13px;box-shadow:0 10px 30px rgba(0,0,0,.28);z-index:70;animation:toastIn .18s ease-out}
#toast[hidden]{display:none}
#undobtn{border:none;background:transparent;color:inherit;font:inherit;font-weight:700;text-decoration:underline;cursor:pointer;padding:0}
#undobtn[hidden]{display:none}
.tile:focus-visible,.kebab:focus-visible,.mark:focus-visible,button.go:focus-visible,input#q:focus-visible,.mbtn:focus-visible,#undobtn:focus-visible,.minput:focus-visible{outline:2px solid var(--nt-focus);outline-offset:2px}
@keyframes markIn{from{opacity:0;transform:translateY(6px)}to{opacity:1;transform:none}}
@keyframes fadeIn{from{opacity:0}to{opacity:1}}
@keyframes pop{from{opacity:0;transform:translateY(10px) scale(.98)}to{opacity:1;transform:none}}
@keyframes toastIn{from{opacity:0;transform:translate(-50%,8px)}to{opacity:1;transform:translate(-50%,0)}}
@media (max-width:640px){body{padding-top:8vh}h1{font-size:34px}.sub{margin-bottom:20px}.sect{margin-top:22px}}
@media (prefers-reduced-motion: reduce){.tile,.mark,.logo,.modal,.mcard,#toast{animation:none}button.go:active,.mark:active,.tile:active{transform:none}}</style>"###;

const NEWTAB_BODY: &str = r###"<h1>RustBrave</h1><div class="sub">Fastest, lightest - private by default.</div><form id="f"><input id="q" placeholder="Search Google or enter a URL" autocomplete="off" role="searchbox" aria-expanded="false" aria-haspopup="listbox" aria-autocomplete="list"><button class="go" type="submit">Search</button><div id="suggest" role="listbox" aria-label="Suggestions" hidden></div></form><div class="sect" id="shlbl">Shortcuts</div><div id="tops" aria-label="Shortcuts"></div><div class="sect" id="bklbl" hidden>Bookmarks</div><div id="marks" aria-label="Bookmarks"></div><div class="sect" id="rclbl" hidden>Recent</div><div id="recent" aria-label="Recent sites"></div><div id="topmodal" class="modal" hidden><div class="mcard" role="dialog" aria-modal="true" aria-labelledby="mtitle"><h3 id="mtitle">Add site</h3><label class="mlabel" for="mname">Name (optional)</label><input class="minput" id="mname" autocomplete="off" maxlength="64"><label class="mlabel" for="murl">URL</label><input class="minput" id="murl" autocomplete="off" placeholder="example.com" spellcheck="false"><p class="err" id="merr" role="alert" hidden></p><div class="mactions"><button class="mbtn" id="mcancel" type="button">Cancel</button><button class="mbtn primary" id="msave" type="button">Save</button></div></div></div><div id="toast" role="status" aria-live="polite" hidden><span id="toastmsg"></span><button id="undobtn" type="button" hidden>Undo</button></div>"###;

const NEWTAB_TAIL: &str = r###";function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
var q=document.getElementById('q'),sugBox=document.getElementById('suggest'),sugItems=[],sugSel=-1,sugTimer=0;
function rbSugRender(){sugBox.innerHTML='';sugItems.forEach(function(it,i){var b=document.createElement('button');b.type='button';b.className='sugg'+(i===sugSel?' sel':'');b.id='sugopt'+i;b.setAttribute('role','option');b.setAttribute('aria-selected',i===sugSel?'true':'false');var t=document.createElement('span');t.className='sgt';t.textContent=it.t||it.u;b.appendChild(t);var u=document.createElement('span');u.className='sgu';u.textContent=it.u;b.appendChild(u);b.addEventListener('mousedown',function(e){e.preventDefault();rbIpc('go\t'+it.u);rbSugHide();});sugBox.appendChild(b);});sugBox.hidden=!sugItems.length;q.setAttribute('aria-expanded',sugItems.length?'true':'false');if(sugSel>=0)q.setAttribute('aria-activedescendant','sugopt'+sugSel);else q.removeAttribute('aria-activedescendant');}
function rbSugHide(){sugBox.hidden=true;sugSel=-1;q.setAttribute('aria-expanded','false');q.removeAttribute('aria-activedescendant');}
window.rbSuggest=function(d){if(!d||d.for!==q.value)return;sugItems=d.items||[];sugSel=-1;rbSugRender();};
window.rbSuggestRemote=function(d){if(!d||d.for!==q.value)return;(d.items||[]).forEach(function(it){if(!sugItems.some(function(x){return x.u===it.u;}))sugItems.push(it);});if(sugItems.length>8)sugItems=sugItems.slice(0,8);rbSugRender();};
q.addEventListener('input',function(){clearTimeout(sugTimer);var v=q.value;sugTimer=setTimeout(function(){if(q.value!==v)return;if(!v.trim()){rbSugHide();return;}rbIpc('suggest\t'+v);},120);});
q.addEventListener('blur',function(){setTimeout(rbSugHide,150);});
q.addEventListener('keydown',function(e){if(e.key==='ArrowDown'&&sugItems.length){e.preventDefault();sugSel=(sugSel+1)%sugItems.length;rbSugRender();}else if(e.key==='ArrowUp'&&sugItems.length){e.preventDefault();sugSel=(sugSel<=0?sugItems.length-1:sugSel-1);rbSugRender();}else if(e.key==='Escape'){rbSugHide();}});
document.getElementById('f').onsubmit=function(e){e.preventDefault();var v=q.value;if(sugSel>=0&&sugItems[sugSel])v=sugItems[sugSel].u;rbIpc('go\t'+v);rbSugHide();};
function el(tag,cls,txt){var e=document.createElement(tag);if(cls)e.className=cls;if(txt!=null)e.textContent=txt;return e;}
function rbLetter(s){var c=String(s||'?').trim().charAt(0);return (c||'?').toUpperCase();}
function rbHue(s){var h=0;for(var i=0;i<s.length;i++)h=(h*31+s.charCodeAt(i))%360;return h;}
var topsEl=document.getElementById('tops'),marksEl=document.getElementById('marks'),recentEl=document.getElementById('recent');
var shLbl=document.getElementById('shlbl'),bkLbl=document.getElementById('bklbl'),rcLbl=document.getElementById('rclbl');
var modal=document.getElementById('topmodal'),mTitle=document.getElementById('mtitle'),mName=document.getElementById('mname'),mUrl=document.getElementById('murl'),mErr=document.getElementById('merr');
var editing=-1,menu=null,undoData=null,toastTimer=0,lastFocus=null;
function closeMenu(){if(menu){menu.remove();menu=null;}var ks=document.querySelectorAll('.kebab[aria-expanded="true"]');for(var i=0;i<ks.length;i++)ks[i].setAttribute('aria-expanded','false');}
function showErr(t){mErr.textContent=t||'';mErr.hidden=!t;}
function openMenu(i,wrap){closeMenu();var m=el('div','tmenu');m.setAttribute('role','menu');m.setAttribute('aria-label','Shortcut options');
 function item(label,fn,opts){var b=el('button','tmi'+(opts&&opts.danger?' danger':''),label);b.type='button';b.setAttribute('role','menuitem');if(opts&&opts.disabled){b.disabled=true;}else{b.onclick=function(e){e.stopPropagation();closeMenu();fn();};}m.appendChild(b);return b;}
 item('Edit',function(){startEdit(i);});
 item('Move left',function(){rbIpc('topmove\t'+JSON.stringify({from:i,to:i-1}));},{disabled:i===0});
 item('Move right',function(){rbIpc('topmove\t'+JSON.stringify({from:i,to:i+1}));},{disabled:i>=(S||[]).length-1});
 item('Remove',function(){rbIpc('topremove\t'+i);},{danger:true});
 wrap.appendChild(m);menu=m;var f=m.querySelector('button:not([disabled])');if(f)f.focus();
}
function renderTops(){closeMenu();topsEl.innerHTML='';shLbl.hidden=!!INC;topsEl.hidden=!!INC;
 if(INC)return;
 (S||[]).forEach(function(s,i){
  var wrap=el('div','tilewrap');
  var btn=el('button','tile');btn.type='button';btn.draggable=true;btn.title=(s.t||s.u)+' - '+s.u;btn.setAttribute('aria-label','Open '+(s.t||s.u));btn.style.animationDelay=(i*24)+'ms';
  btn.onclick=function(){rbIpc('go\t'+s.u);};
  btn.addEventListener('dragstart',function(e){try{e.dataTransfer.setData('text/plain',String(i));e.dataTransfer.effectAllowed='move';}catch(x){}wrap.classList.add('dragging');});
  btn.addEventListener('dragend',function(){wrap.classList.remove('dragging');});
  wrap.addEventListener('dragover',function(e){e.preventDefault();try{e.dataTransfer.dropEffect='move';}catch(x){}wrap.classList.add('drop');});
  wrap.addEventListener('dragleave',function(){wrap.classList.remove('drop');});
  wrap.addEventListener('drop',function(e){e.preventDefault();wrap.classList.remove('drop');var from=-1;try{from=parseInt(e.dataTransfer.getData('text/plain'),10);}catch(x){}if(from>=0&&from!==i)rbIpc('topmove\t'+JSON.stringify({from:from,to:i}));});
  var ico;
  if(s.f){ico=document.createElement('img');ico.src=s.f;ico.alt='';ico.draggable=false;ico.className='ico';}
  else{ico=el('span','ico ph',rbLetter(s.t||s.u));ico.style.setProperty('--h',String(rbHue(s.u)));}
  btn.appendChild(ico);btn.appendChild(el('span','lbl',s.t||s.u));
  var keb=el('button','kebab','\u22EE');keb.type='button';keb.setAttribute('aria-haspopup','menu');keb.setAttribute('aria-expanded','false');keb.setAttribute('aria-label','Options for '+(s.t||s.u));
  keb.onclick=function(e){e.stopPropagation();var open=menu&&menu.parentNode===wrap;closeMenu();if(!open){openMenu(i,wrap);keb.setAttribute('aria-expanded','true');}};
  wrap.appendChild(btn);wrap.appendChild(keb);topsEl.appendChild(wrap);
 });
 var add=el('button','tile tile-add');add.type='button';add.setAttribute('aria-label','Add shortcut');
 add.appendChild(el('span','ico','+'));add.appendChild(el('span','lbl','Add site'));
 add.onclick=function(){startAdd();};
 topsEl.appendChild(add);
}
function renderChips(){
 marksEl.innerHTML='';recentEl.innerHTML='';
 var b=B||[],t=(INC?[]:(T||[]));
 bkLbl.hidden=!b.length;marksEl.hidden=!b.length;
 rcLbl.hidden=!t.length;recentEl.hidden=!t.length;
 b.forEach(function(x,i){var btn=el('button','mark',x.t||x.u);btn.type='button';btn.style.animationDelay=(i*24)+'ms';btn.onclick=function(){rbIpc('go\t'+x.u);};marksEl.appendChild(btn);});
 t.forEach(function(x,i){var btn=el('button','mark mark-recent');btn.type='button';btn.style.animationDelay=(i*24)+'ms';btn.onclick=function(){rbIpc('go\t'+x.u);};if(x.f){var img=document.createElement('img');img.src=x.f;img.alt='';img.draggable=false;img.className='chipico';btn.appendChild(img);}btn.appendChild(el('span',null,x.t||x.u));recentEl.appendChild(btn);});
}
function startAdd(){lastFocus=document.activeElement;editing=-1;mTitle.textContent='Add site';mName.value='';mUrl.value='';showErr('');modal.hidden=false;setTimeout(function(){mUrl.focus();},20);}
function startEdit(i){var s=(S||[])[i];if(!s)return;lastFocus=document.activeElement;editing=i;mTitle.textContent='Edit site';mName.value=s.t||'';mUrl.value=s.u||'';showErr('');modal.hidden=false;setTimeout(function(){mName.focus();mName.select();},20);}
function closeModal(){if(modal.hidden)return;modal.hidden=true;editing=-1;showErr('');if(lastFocus&&lastFocus.focus)lastFocus.focus();lastFocus=null;closeMenu();}
document.getElementById('mcancel').onclick=closeModal;
document.getElementById('msave').onclick=function(){
 var u=mUrl.value.trim();
 if(!u){showErr('Enter a web address such as example.com.');mUrl.focus();return;}
 if(editing>=0)rbIpc('topedit\t'+JSON.stringify({i:editing,t:mName.value,u:u}));
 else rbIpc('topadd\t'+JSON.stringify({t:mName.value,u:u}));
};
modal.addEventListener('mousedown',function(e){if(e.target===modal)closeModal();});
[mName,mUrl].forEach(function(inp){inp.addEventListener('keydown',function(e){if(e.key==='Enter'){e.preventDefault();document.getElementById('msave').click();}});});
function rbToast(msg,data){var t=document.getElementById('toast');document.getElementById('toastmsg').textContent=msg;undoData=data||null;document.getElementById('undobtn').hidden=!undoData;t.hidden=false;clearTimeout(toastTimer);toastTimer=setTimeout(function(){t.hidden=true;},5000);}
document.getElementById('undobtn').onclick=function(){if(undoData)rbIpc('topundo\t'+JSON.stringify(undoData));undoData=null;document.getElementById('toast').hidden=true;};
document.addEventListener('keydown',function(e){if(e.key!=='Escape')return;if(menu){closeMenu();}else if(!modal.hidden){closeModal();}});
document.addEventListener('mousedown',function(e){if(menu&&!menu.contains(e.target)&&!(e.target.classList&&e.target.classList.contains('kebab')))closeMenu();},true);
window.rbTopRender=function(list){S=list||[];renderTops();};
window.rbTopError=function(msg){showErr(msg);};
window.rbTopSaved=function(){closeModal();};
window.rbTopToast=function(msg,data){rbToast(msg,data);};
renderTops();renderChips();
</script></body></html>"###;

const SETTINGS_CSS: &str = r###"<style>:root{--s-bg:#f6f2ea;--s-fg:#201a15;--s-dim:#6b6259;--s-border:#e3dccd;--s-card:#fffdf8;--s-hover:#f3eee3;--s-accent:#b0450a;--s-accent-soft:#fbe9d9;--s-danger:#b3261e}html[data-theme="dark"]{--s-bg:#16130f;--s-fg:#f2ead9;--s-dim:#b3a893;--s-border:#3d362c;--s-card:#211c17;--s-hover:#2e2822;--s-accent:#ff8a3d;--s-accent-soft:#3a2a1c;--s-danger:#f28b82}body{margin:0;padding:32px 6vw 48px;font-family:'Segoe UI',system-ui,sans-serif;background:var(--s-bg);color:var(--s-fg);transition:background-color .2s ease-out,color .2s ease-out}h1{font-size:30px;font-weight:600;margin:0 0 6px}.lead{color:var(--s-dim);font-size:14px;margin:0 0 26px}section{background:var(--s-card);border:1px solid var(--s-border);border-radius:12px;box-shadow:0 1px 3px rgba(58,42,20,.07);padding:18px 22px;margin-bottom:16px;max-width:860px;animation:secIn .24s ease-out both}section:nth-of-type(2){animation-delay:40ms}section:nth-of-type(3){animation-delay:80ms}section:nth-of-type(4){animation-delay:120ms}section:nth-of-type(5){animation-delay:160ms}h2{font-size:14px;font-weight:600;margin:0 0 12px;color:var(--s-fg)}.opt{display:inline-flex;align-items:center;gap:8px;border:1px solid var(--s-border);background:transparent;color:var(--s-fg);border-radius:18px;padding:8px 18px;font-size:13px;cursor:pointer;margin:0 10px 8px 0;transition:background-color .12s ease-out,border-color .12s ease-out,transform .15s ease-out}.opt:hover{background:var(--s-hover)}.opt:active{transform:scale(.97)}.opt.on{border-color:var(--s-accent);color:var(--s-accent);background:var(--s-accent-soft);font-weight:600}.opt:focus-visible{outline:2px solid var(--s-accent);outline-offset:2px}.note{color:var(--s-dim);font-size:13px;margin:8px 0 0;line-height:1.5}.lrow{display:flex;gap:12px;font-size:13px;padding:5px 2px;border-bottom:1px solid var(--s-border)}.lrow:last-child{border-bottom:none}.lname{font-weight:600}.lstat{color:var(--s-dim)}.kv{font-size:13px;color:var(--s-dim);margin:4px 0}.kv b{color:var(--s-fg);font-weight:600}@keyframes secIn{from{opacity:0;transform:translateY(8px)}to{opacity:1;transform:none}}.slogo{width:72px;height:72px;object-fit:contain;display:block;margin-bottom:12px}@media (prefers-reduced-motion: reduce){section{animation:none}.opt:active{transform:none}}</style>"###;

const SETTINGS_BODY: &str = r###"<h1>Settings</h1><p class="lead">RustBrave preferences - saved locally, applied immediately.</p>
<section><h2>Appearance</h2><div id="themes"></div></section>
<section><h2>Search engine</h2><div id="engines"></div><div id="suggestrow"></div><p class="note">Remote suggestions send the text you type in the address bar to Google's autocomplete endpoint (suggestqueries.google.com) over HTTP and show its completions. Requires the Google or DuckDuckGo search engine. Off by default - nothing is sent while off. Suggestions from your own history and bookmarks always work offline.</p></section>
<section><h2>Privacy</h2><div class="kv" id="blocking"></div><div id="listrows"></div><div style="margin-top:10px"><button class="opt" id="updatelists" type="button">Update filter lists</button></div><p class="note">EasyList and EasyPrivacy update automatically from their canonical source (easylist.to) and fall back to the installed copy when offline. A bundled 16-domain tracker list always blocks unless Shields is down for the site or the blocker is off. Each .txt file in the filters folder of the RustBrave data directory is one enabled list (add your own with list-add). Favicons are fetched by the browser itself and cached locally. Nothing is sent to any RustBrave server.</p></section>
<section><h2>Clear browsing data</h2><div id="clears"></div><p class="note" id="cleared" hidden></p></section>
<section><h2>About</h2><img class="slogo" src="@@LOGO@@" alt="RustBrave logo"><div class="kv" id="about"></div><h2 style="margin-top:22px">Diagnostics</h2><pre id="diag" style="white-space:pre-wrap;font-size:12px;line-height:1.55;background:var(--s-hover);border-radius:10px;padding:12px 14px;overflow:auto"></pre><div style="margin-top:10px"><button class="opt" id="copydiag" type="button">Copy diagnostics</button></div><p class="note">Safe to share when reporting a problem: versions, list status, and counts only - never history, cookies, or page content.</p></section>"###;

const SETTINGS_TAIL: &str = r###";function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
function opt(label,on){var b=document.createElement('button');b.className='opt'+(on?' on':'');b.setAttribute('aria-pressed',on?'true':'false');b.textContent=label;return b;}
function render(d){document.getElementById('themes').innerHTML='';document.getElementById('engines').innerHTML='';document.getElementById('clears').innerHTML='';document.getElementById('listrows').innerHTML='';
[['light','Light'],['dark','Dark'],['system','Follow system']].forEach(function(p){var b=opt(p[1],d.theme===p[0]);b.onclick=function(){rbIpc('settheme\t'+p[0]);};document.getElementById('themes').appendChild(b);});
[['google','Google'],['duckduckgo','DuckDuckGo'],['brave','Brave Search']].forEach(function(p){var b=opt(p[1],d.engine===p[0]);b.onclick=function(){rbIpc('engine\t'+p[0]);};document.getElementById('engines').appendChild(b);});
var srow=document.getElementById('suggestrow');srow.innerHTML='';var stx=document.createElement('span');stx.innerHTML='Remote suggestions <b>'+(d.suggest_remote?'on':'off')+'</b>';srow.appendChild(stx);[['on','On'],['off','Off']].forEach(function(p){var b=opt(p[1],(p[0]==='on')===!!d.suggest_remote);b.onclick=function(){rbIpc('setsuggest\t'+p[0]);};srow.appendChild(document.createTextNode(' '));srow.appendChild(b);});
var bl=document.getElementById('blocking');bl.innerHTML='';var btxt=document.createElement('span');btxt.innerHTML='Blocker <b>'+(d.blocker_on?'on':'off')+'</b> - '+d.lists.length+' list'+(d.lists.length===1?'':'s')+' loaded. Blocked <b>'+d.blocked_total+'</b> all time.';bl.appendChild(btxt);[['on','Blocker on'],['off','Blocker off']].forEach(function(p){var b=opt(p[1],(p[0]==='on')===!!d.blocker_on);b.onclick=function(){rbIpc('setblocker\t'+p[0]);};bl.appendChild(document.createTextNode(' '));bl.appendChild(b);});
(d.lists||[]).forEach(function(l){var row=document.createElement('div');row.className='lrow';var n=document.createElement('span');n.className='lname';n.textContent=l.title||l.name;row.appendChild(n);var s=document.createElement('span');s.className='lstat';var st='unreadable';if(l.ok){st=l.rules+' basic rules, '+l.skipped+' advanced lines';if(l.starter)st+=' (bundled starter - update for full coverage)';else if(l.updated)st+=' \u00B7 updated '+l.updated+(l.version?' \u00B7 v'+l.version:'');}if(l.status&&l.status.indexOf('error:')===0)st+=' \u00B7 update failed, keeping last good copy';s.textContent=st;row.appendChild(s);document.getElementById('listrows').appendChild(row);});var ub=document.getElementById('updatelists');if(ub)ub.onclick=function(){rbIpc('updatelists');ub.textContent='Updating\u2026';};
[['history','History'],['downloads','Downloads list'],['favicons','Favicon cache']].forEach(function(p){var b=opt(p[1],false);b.onclick=function(){rbIpc('cleardata\t'+p[0]);};document.getElementById('clears').appendChild(b);});
document.getElementById('about').innerHTML='RustBrave <b>v'+d.version+'</b> &middot; engine <b>'+d.engine_name+'</b> &middot; executable <b>'+d.exe+'</b>';var dg=document.getElementById('diag');if(dg)dg.textContent=d.diag||'';var cd=document.getElementById('copydiag');if(cd)cd.onclick=function(){var t=d.diag||'';if(navigator.clipboard&&navigator.clipboard.writeText){navigator.clipboard.writeText(t).then(function(){cd.textContent='Copied';setTimeout(function(){cd.textContent='Copy diagnostics';},1600);},function(){});}else if(dg){var r=document.createRange();r.selectNodeContents(dg);var s=window.getSelection();s.removeAllRanges();s.addRange(r);}};}
window.rbSettingsData=function(d){render(d);};
render(D);
</script></body></html>"###;

const CHROME_HTML: &str = r###"<!doctype html><html lang="en"><head><meta charset="utf-8"><style>
:root{--bg-chrome:#ece7de;--toolbar:#fffdf8;--fg:#201a15;--fg-dim:#6b6259;--fg-faint:#7d6f61;--tab-bg:#ddd5c7;--tab-hover:#e6dfd2;--tab-active:#fffdf8;--tab-fg:#57504a;--inc-bg:#8f8bb5;--inc-hover:#a5a1c9;--inc-active:#4c4a75;--border:#e3dccd;--hover:#f3eee3;--press:#eae2d0;--accent:#c14e08;--accent-fg:#ffffff;--accent-soft:#fbe9d9;--addr-bg:#f3eee3;--panel:#fffdf8;--focus:#c14e08;--focus-ring:rgba(193,78,8,.28);--shadow-pop:0 16px 40px rgba(58,42,20,.20);--star:#c47f00}
html[data-theme="dark"]{--bg-chrome:#16130f;--toolbar:#201c17;--fg:#f2ead9;--fg-dim:#b3a893;--fg-faint:#8f8672;--tab-bg:#2b2620;--tab-hover:#383128;--tab-active:#201c17;--tab-fg:#d8cfc0;--inc-bg:#4a4763;--inc-hover:#5b5878;--inc-active:#6a6690;--border:#3d362c;--hover:#2e2822;--press:#3b342b;--accent:#ff8a3d;--accent-fg:#2a1503;--accent-soft:#3a2a1c;--addr-bg:#2e2822;--panel:#262019;--focus:#ff8a3d;--focus-ring:rgba(255,138,61,.35);--shadow-pop:0 16px 40px rgba(0,0,0,.55);--star:#f9ab00}
html,body{height:100%;margin:0;overflow:hidden;font-family:'Segoe UI',system-ui,sans-serif;color:var(--fg);background:var(--bg-chrome)}
body{display:flex;flex-direction:column;transition:background-color .22s ease-out,color .22s ease-out}
[hidden]{display:none!important}
#tabbar{display:flex;align-items:flex-end;flex:0 0 34px;box-sizing:border-box;user-select:none;background:var(--bg-chrome)}
#tabs{display:flex;align-items:flex-end;gap:2px;padding:6px 8px 0;flex:1;min-width:0;box-sizing:border-box}
.tab{display:flex;align-items:center;gap:6px;max-width:210px;flex:0 1 210px;min-width:0;height:28px;padding:0 8px 0 12px;border:none;border-radius:9px 9px 0 0;background:var(--tab-bg);color:var(--tab-fg);font-size:12px;cursor:pointer;transition:background-color .12s ease-out,color .12s ease-out}
.tab:hover:not(.active){background:var(--tab-hover)}
.tab.active{background:var(--tab-active);color:var(--fg)}
.tab.incognito{background:var(--inc-bg);color:#ffffff}
.tab.incognito.active{background:var(--inc-active);color:#ffffff}
.tab.tab-in{animation:tabIn .16s ease-out}
.tab.closing{opacity:0;transform:scaleX(.6);transition:opacity .12s ease-out,transform .12s ease-out}
@keyframes tabIn{from{opacity:0;transform:translateX(-6px)}to{opacity:1;transform:none}}
.aud{flex:0 0 auto;display:flex;align-items:center;color:var(--fg-dim);cursor:pointer;padding:3px;border-radius:6px;transition:background-color .12s ease-out,color .12s ease-out}.aud:hover{background:var(--hover);color:var(--fg)}.aud .ic{width:14px;height:14px}.aud.muted{opacity:.55}.tabfav{flex:0 0 auto;width:14px;height:14px;border-radius:3px;object-fit:contain;display:block}
.tile{flex:0 0 auto;width:14px;height:14px;border-radius:50%;color:#ffffff;font-size:9px;font-weight:600;line-height:14px;text-align:center;user-select:none}
.spin{flex:0 0 auto;width:12px;height:12px;border-radius:50%;border:2px solid transparent;border-top-color:var(--accent);border-right-color:var(--accent);animation:spin .8s linear infinite}
@keyframes spin{to{transform:rotate(360deg)}}
.tabtitle{flex:1;min-width:0;text-align:left;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.tabclose{flex:0 0 auto;width:16px;height:16px;border-radius:50%;display:flex;align-items:center;justify-content:center;cursor:pointer;transition:background-color .12s ease-out,transform .15s ease-out}
.tabclose .ic{width:12px;height:12px;stroke-width:3}
.tabclose:hover{background:var(--press)}
.tabclose:active{transform:scale(.9)}
#newtabbtn,#incognitobtn{flex:0 0 auto;width:28px;height:28px;border:none;border-radius:50%;background:transparent;color:var(--tab-fg);cursor:pointer;display:inline-flex;align-items:center;justify-content:center;align-self:center;transition:background-color .12s ease-out,color .12s ease-out,transform .15s ease-out}
#newtabbtn:hover,#incognitobtn:hover{background:var(--tab-hover)}
#newtabbtn:active,#incognitobtn:active{transform:scale(.96)}
#toolbar{display:flex;align-items:center;gap:2px;background:var(--toolbar);padding:7px 8px;flex:0 0 48px;box-sizing:border-box;border-bottom:1px solid var(--border);position:relative;user-select:none;transition:background-color .22s ease-out}
.ic{width:16px;height:16px;stroke:currentColor;fill:none;stroke-width:2.25;stroke-linecap:round;stroke-linejoin:round;display:block}
.tbtn{flex:0 0 auto;width:32px;height:32px;border:none;border-radius:50%;background:transparent;font-size:16px;color:var(--fg-dim);cursor:pointer;display:inline-flex;align-items:center;justify-content:center;transition:background-color .12s ease-out,color .12s ease-out,transform .15s ease-out}
.tbtn:hover{background:var(--hover);color:var(--fg)}
.tbtn:active{transform:scale(.96)}
.tbtn.wide{width:auto;border-radius:16px;padding:0 12px;font-size:13px}
.addrwrap{flex:1;display:flex;position:relative;min-width:60px}.sbtn{position:absolute;right:4px;top:50%;transform:translateY(-50%);width:28px;height:28px;border:none;border-radius:50%;background:transparent;color:var(--fg-dim);display:flex;align-items:center;justify-content:center;cursor:pointer;padding:0;transition:background-color .12s ease-out,color .12s ease-out}.sbtn:hover{background:var(--hover);color:var(--fg)}.sbtn.down{color:var(--accent)}.sbtn .ic{width:17px;height:17px}#addr{flex:1;height:34px;border-radius:17px;border:1px solid transparent;background:var(--addr-bg);color:var(--fg);padding:0 16px;font-size:14px;outline:none;min-width:60px;transition:background-color .12s ease-out,border-color .12s ease-out,box-shadow .12s ease-out}
#addr:focus{border-color:var(--focus);box-shadow:0 1px 6px rgba(32,33,36,.18)}
#addr::placeholder{color:var(--fg-dim)}
#addr{padding-right:36px}
.tbtn:focus-visible,#newtabbtn:focus-visible,#incognitobtn:focus-visible,.tab:focus-visible,.mark:focus-visible,.prow:focus-visible,.opt:focus-visible{outline:2px solid var(--focus);outline-offset:2px}
#star.on{color:var(--star)}
#star.on svg{fill:currentColor}
#findbtn.on{color:var(--accent);background:var(--accent-soft)}
#zoomlabel{font-size:12px;color:var(--fg-dim);min-width:38px;text-align:center;font-variant-numeric:tabular-nums}
#loadbar{position:absolute;left:0;right:0;bottom:-1px;height:3px;overflow:hidden;opacity:0;transition:opacity .15s ease-out;pointer-events:none;z-index:6}
#loadbar.on{opacity:1}
#loadbar::before{content:'';position:absolute;left:-40%;width:40%;height:100%;background:var(--accent);animation:loadslide 1s ease-in-out infinite}
@keyframes loadslide{to{left:110%}}
#findbar{display:flex;align-items:center;gap:6px;background:var(--toolbar);padding:5px 10px;flex:0 0 36px;box-sizing:border-box;border-bottom:1px solid var(--border);transition:background-color .22s ease-out}
#findtext{flex:1;height:26px;border:1px solid var(--border);border-radius:13px;padding:0 12px;font-size:13px;outline:none;background:transparent;color:var(--fg);transition:border-color .12s ease-out,box-shadow .12s ease-out}
#findtext:focus{border-color:var(--focus);box-shadow:0 0 0 2px var(--focus-ring)}
.pop{position:absolute;top:86px;right:8px;width:340px;max-width:94vw;background:var(--panel);border:1px solid var(--border);border-radius:16px;box-shadow:var(--shadow-pop);padding:14px 16px;z-index:8;box-sizing:border-box}
.pop:not([hidden]){animation:panelIn .18s ease-out both}
.shead{display:flex;align-items:center;gap:10px;font-weight:600;font-size:15px}
.shead .sic{display:flex;color:var(--accent)}
.shead .sp{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.ssub{color:var(--fg-dim);font-size:12.5px;margin:3px 0 12px 30px}
.sstat{background:var(--hover);border-radius:10px;padding:10px 12px;font-size:13.5px;text-align:center;margin-bottom:10px}
.sstat b{font-size:16px}
.sev{font-size:12px;color:var(--fg-dim);padding:2px 2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.snote{color:var(--fg-dim);font-size:12px;line-height:1.5;text-align:center;margin-top:8px}
.sadv{display:flex;align-items:center;gap:8px;width:100%;padding:10px 2px 2px;background:none;border:none;border-top:1px solid var(--border);color:var(--fg);font-size:13px;cursor:pointer;margin-top:12px;text-align:left}
.sadv:hover{background:var(--hover)}
.sadv span:first-of-type{flex:1}
.switch{position:relative;display:inline-block;width:44px;height:24px;flex:0 0 auto}
.switch input{opacity:0;position:absolute;inset:0;width:100%;height:100%;margin:0;cursor:pointer;z-index:1}
.switch .track{position:absolute;inset:0;border-radius:12px;background:var(--press);transition:background-color .15s ease-out;cursor:pointer}
.switch .track::after{content:'';position:absolute;left:3px;top:3px;width:18px;height:18px;border-radius:50%;background:#ffffff;box-shadow:0 1px 3px rgba(0,0,0,.3);transition:transform .15s ease-out}
.switch input:checked+.track{background:var(--accent)}
.switch input:checked+.track::after{transform:translateX(20px)}
.switch input:focus-visible+.track{outline:2px solid var(--focus);outline-offset:2px}
.mrow{display:flex;align-items:center;gap:10px;padding:8px 0;border-bottom:1px solid var(--border)}
.mrow:last-child{border-bottom:none}
.mtitle{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:13px}
.mbtn{flex:0 0 auto;width:30px;height:30px;border:none;border-radius:50%;background:transparent;color:var(--fg);display:flex;align-items:center;justify-content:center;cursor:pointer;padding:0;transition:background-color .12s ease-out}
.mbtn:hover{background:var(--hover)}
.mvol{flex:0 0 110px;accent-color:var(--accent)}
@media (prefers-reduced-motion: reduce){.switch .track,.switch .track::after{transition:none}.pop:not([hidden]){animation:none}}
#panel{position:absolute;left:0;right:0;top:82px;bottom:0;background:var(--panel);overflow-y:auto;padding:10px 16px 16px;z-index:5;box-sizing:border-box;border-bottom:1px solid var(--border);transition:background-color .22s ease-out}
#dlpanel{position:absolute;left:0;right:0;top:82px;bottom:0;background:var(--panel);overflow-y:auto;padding:10px 16px 16px;z-index:5;box-sizing:border-box;border-bottom:1px solid var(--border);transition:background-color .22s ease-out}
body.find-open #panel,body.find-open #dlpanel,body.find-open .pop{top:118px}
#panel:not([hidden]),#dlpanel:not([hidden]){animation:panelIn .18s ease-out}
@keyframes panelIn{from{opacity:0;transform:translateY(-4px)}to{opacity:1;transform:none}}
@keyframes panelFade{from{opacity:0}to{opacity:1}}
html.theming body,html.theming #toolbar,html.theming .tab,html.theming #panel,html.theming #dlpanel,html.theming #findbar{transition:background-color .22s ease-out,color .22s ease-out,border-color .22s ease-out}
.psec{font-size:12px;font-weight:600;color:var(--fg-dim);margin:10px 0 4px}
.pempty{font-size:13px;color:var(--fg-faint);padding:2px 4px}
.prow{display:flex;gap:10px;width:100%;text-align:left;border:none;background:transparent;padding:6px 8px;border-radius:8px;cursor:pointer;font-size:13px;color:var(--fg);transition:background-color .12s ease-out}
.prow:hover{background:var(--hover)}
.prow:active{background:var(--press)}
.ptitle{flex:0 1 auto;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--fg)}
.purl{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--fg-faint)}
@media (prefers-reduced-motion: reduce){
#panel:not([hidden]),#dlpanel:not([hidden]){animation:panelFade .12s ease-out}
.tbtn:active,#newtabbtn:active,#incognitobtn:active,.tabclose:active{transform:none}
.tab.tab-in{animation:none}
.tab.closing{transition:none;opacity:1;transform:none}
#loadbar::before{animation:none;left:0;width:100%}
.spin{animation-duration:1.6s}
body,#toolbar,#panel,#dlpanel,#findbar{transition:none}
}
</style></head><body>
<svg width="0" height="0" style="position:absolute" aria-hidden="true"><symbol id="i-back" viewBox="0 0 24 24"><path d="m15 18-6-6 6-6"/></symbol><symbol id="i-fwd" viewBox="0 0 24 24"><path d="m9 18 6-6-6-6"/></symbol><symbol id="i-reload" viewBox="0 0 24 24"><path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/></symbol><symbol id="i-home" viewBox="0 0 24 24"><path d="M15 21v-8a1 1 0 0 0-1-1h-4a1 1 0 0 0-1 1v8"/><path d="M3 10a2 2 0 0 1 .709-1.528l7-5.999a2 2 0 0 1 2.582 0l7 5.999A2 2 0 0 1 21 10v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></symbol><symbol id="i-star" viewBox="0 0 24 24"><path d="M11.525 2.295a.53.53 0 0 1 .95 0l2.31 4.679a2.123 2.123 0 0 0 1.595 1.16l5.166.756a.53.53 0 0 1 .294.904l-3.736 3.638a2.123 2.123 0 0 0-.611 1.878l.882 5.14a.53.53 0 0 1-.771.56l-4.618-2.428a2.122 2.122 0 0 0-1.973 0L6.396 21.01a.53.53 0 0 1-.77-.56l.881-5.139a2.122 2.122 0 0 0-.611-1.879L2.16 9.795a.53.53 0 0 1 .294-.906l5.165-.755a2.122 2.122 0 0 0 1.597-1.16z"/></symbol><symbol id="i-history" viewBox="0 0 24 24"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/></symbol><symbol id="i-find" viewBox="0 0 24 24"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></symbol><symbol id="i-dl" viewBox="0 0 24 24"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/><path d="M12 15V3"/></symbol><symbol id="i-settings" viewBox="0 0 24 24"><path d="M21 4h-7"/><path d="M10 4H3"/><path d="M21 12h-9"/><path d="M8 12H3"/><path d="M21 20h-5"/><path d="M12 20H3"/><path d="M14 2v4"/><path d="M8 10v4"/><path d="M16 18v4"/></symbol><symbol id="i-plus" viewBox="0 0 24 24"><path d="M5 12h14"/><path d="M12 5v14"/></symbol><symbol id="i-minus" viewBox="0 0 24 24"><path d="M5 12h14"/></symbol><symbol id="i-x" viewBox="0 0 24 24"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></symbol><symbol id="i-incognito" viewBox="0 0 24 24"><circle cx="6" cy="15" r="4"/><circle cx="18" cy="15" r="4"/><path d="M14 15a2 2 0 0 0-2-2 2 2 0 0 0-2 2"/><path d="M2.5 13 5 7c.7-1.3 1.4-2 3-2"/><path d="M21.5 13 19 7c-.7-1.3-1.5-2-3-2"/><symbol id="i-shield" viewBox="0 0 24 24"><path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/></symbol><symbol id="i-vol" viewBox="0 0 24 24"><path d="M11 5 6 9H2v6h4l5 4V5Z"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></symbol><symbol id="i-volx" viewBox="0 0 24 24"><path d="M11 5 6 9H2v6h4l5 4V5Z"/><path d="m22 9-6 6"/><path d="m16 9 6 6"/></symbol><symbol id="i-music" viewBox="0 0 24 24"><path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/></symbol><symbol id="i-play" viewBox="0 0 24 24"><path d="m6 4 14 8-14 8z"/></symbol><symbol id="i-pause" viewBox="0 0 24 24"><path d="M9 4v16"/><path d="M15 4v16"/></symbol></svg>
<div id="tabbar"><div id="tabs" role="tablist" aria-label="Tabs"></div><button id="newtabbtn" title="New tab" aria-label="New tab"><svg class="ic"><use href="#i-plus"/></svg></button><button id="incognitobtn" title="New incognito tab" aria-label="New incognito tab"><svg class="ic"><use href="#i-incognito"/></svg></button></div>
<div id="toolbar">
<button class="tbtn" id="back" title="Back" aria-label="Back"><svg class="ic"><use href="#i-back"/></svg></button>
<button class="tbtn" id="fwd" title="Forward" aria-label="Forward"><svg class="ic"><use href="#i-fwd"/></svg></button>
<button class="tbtn" id="reload" title="Reload" aria-label="Reload"><svg class="ic"><use href="#i-reload"/></svg></button>
<button class="tbtn" id="home" title="Home" aria-label="Home"><svg class="ic"><use href="#i-home"/></svg></button>
<div class="addrwrap"><input id="addr" placeholder="Search Google or enter a URL" autocomplete="off" spellcheck="false" role="searchbox" aria-label="Address and search" aria-expanded="false" aria-haspopup="listbox" aria-autocomplete="list"><button id="shieldbtn" class="sbtn" title="Shields" aria-label="Shields" aria-expanded="false" aria-haspopup="true"><svg class="ic"><use href="#i-shield"/></svg></button></div>
<button class="tbtn" id="mediabtn" title="Media" aria-label="Media" hidden><svg class="ic"><use href="#i-music"/></svg></button><button class="tbtn" id="star" title="Bookmark" aria-label="Bookmark this page" aria-pressed="false"><svg class="ic"><use href="#i-star"/></svg></button>
<button class="tbtn" id="historybtn" title="History and bookmarks" aria-label="History and bookmarks"><svg class="ic"><use href="#i-history"/></svg></button>

<button class="tbtn" id="dlbtn" title="Downloads" aria-label="Downloads"><svg class="ic"><use href="#i-dl"/></svg></button>
<button class="tbtn" id="settingsbtn" title="Settings" aria-label="Settings"><svg class="ic"><use href="#i-settings"/></svg></button>
<button class="tbtn" id="zoomout" title="Zoom out" aria-label="Zoom out"><svg class="ic"><use href="#i-minus"/></svg></button>
<span id="zoomlabel" role="status" aria-label="Zoom level">100%</span>
<button class="tbtn" id="zoomin" title="Zoom in" aria-label="Zoom in"><svg class="ic"><use href="#i-plus"/></svg></button>
</div>
<div id="findbar" hidden><input id="findtext" placeholder="Find in page" aria-label="Find in page" autocomplete="off"><button class="tbtn" id="findnext" title="Find next" aria-label="Find next"><svg class="ic"><use href="#i-fwd"/></svg></button><button class="tbtn" id="findclose" title="Close find" aria-label="Close find"><svg class="ic"><use href="#i-x"/></svg></button></div>
<div id="panel" hidden></div>
<div id="dlpanel" hidden></div>
<div id="shieldpanel" class="pop" hidden></div>
<div id="mediapanel" class="pop" hidden></div>
<div id="loadbar" role="progressbar" aria-label="Page loading" aria-hidden="true"></div>
<script>
var addr=document.getElementById('addr');
function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
// Suggestion dropdown renders in the native popup (the chrome webview is
// only toolbar-high, so an in-page dropdown would be clipped). This side
// owns keyboard state and the optional remote fetch.
var sugItems=[],sugSel=-1,sugTimer=0,sugIsOpen=false;
function rbAddrRect(){try{var r=addr.getBoundingClientRect();return {x:r.left,y:r.top,w:r.width,h:r.height};}catch(e){return {x:0,y:0,w:0,h:0};}}
function rbSugSync(){var rc=rbAddrRect();rbIpc('suggestsel\t'+JSON.stringify({sel:sugSel,x:rc.x,y:rc.y,w:rc.w,h:rc.h}));}
function rbSugHide(){if(!sugIsOpen)return;sugIsOpen=false;sugSel=-1;addr.setAttribute('aria-expanded','false');addr.removeAttribute('aria-activedescendant');rbIpc('suggesthide');}
window.rbSuggestState=function(d){if(!d||d.for!==addr.value)return;sugItems=d.items||[];sugSel=-1;sugIsOpen=sugItems.length>0||!!d.remote;addr.setAttribute('aria-expanded',sugIsOpen?'true':'false');if(sugIsOpen)rbSugSync();};
addr.addEventListener('input',function(){clearTimeout(sugTimer);var v=addr.value;sugTimer=setTimeout(function(){if(addr.value!==v)return;if(!v.trim()){rbSugHide();return;}var rc=rbAddrRect();rbIpc('suggest\t'+JSON.stringify({q:v,x:rc.x,y:rc.y,w:rc.w,h:rc.h}));},120);});
addr.addEventListener('blur',function(){setTimeout(function(){if(document.activeElement!==addr)rbSugHide();},150);});
addr.addEventListener('keydown',function(e){
if(e.key==='ArrowDown'&&sugItems.length){e.preventDefault();sugSel=(sugSel+1)%sugItems.length;addr.setAttribute('aria-activedescendant','sugopt'+sugSel);rbSugSync();return;}
if(e.key==='ArrowUp'&&sugItems.length){e.preventDefault();sugSel=(sugSel<=0?sugItems.length-1:sugSel-1);addr.setAttribute('aria-activedescendant','sugopt'+sugSel);rbSugSync();return;}
if(e.key==='Escape'){rbSugHide();return;}
if(e.key==='Enter'){if(sugSel>=0&&sugItems[sugSel]){rbIpc('go\t'+sugItems[sugSel].u);}else{rbIpc('go\t'+addr.value);}rbSugHide();}
});
document.addEventListener('keydown',function(e){try{if(e.ctrlKey&&!e.altKey){var k=(e.key||'').toLowerCase();if(k==='f'){e.preventDefault();rbIpc('findtoggle');}else if(k==='l'){e.preventDefault();addr.focus();addr.select();}else if(k==='t'){e.preventDefault();rbIpc('key\tnewtab');}else if(k==='w'){e.preventDefault();rbIpc('key\tclosetab');}else if(k==='n'&&e.shiftKey){e.preventDefault();rbIpc('key\tincognito');}else if(k==='tab'){e.preventDefault();rbIpc('key\t'+(e.shiftKey?'cycleprev':'cyclenext'));}}}catch(err){}});
document.getElementById('back').onclick=function(){rbIpc('back');};
document.getElementById('fwd').onclick=function(){rbIpc('forward');};
document.getElementById('reload').onclick=function(){rbIpc('reload');};
document.getElementById('home').onclick=function(){rbIpc('home');};
document.getElementById('star').onclick=function(){rbIpc('star');};
document.getElementById('historybtn').onclick=function(){rbIpc('history');};
document.addEventListener('mousedown',function(e){try{if(e.target.closest&&e.target.closest('#historybtn,#dlbtn,#shieldbtn,#mediabtn'))return;rbIpc('paneloutside');}catch(err){}},true);
document.getElementById('dlbtn').onclick=function(){rbIpc('downloads');};
document.getElementById('settingsbtn').onclick=function(){rbIpc('settings');};
document.getElementById('shieldbtn').onclick=function(){rbIpc('shieldspanel');};
document.getElementById('mediabtn').onclick=function(){rbIpc('mediapanel');};
document.getElementById('zoomin').onclick=function(){rbIpc('zoomin');};
document.getElementById('zoomout').onclick=function(){rbIpc('zoomout');};
document.getElementById('newtabbtn').onclick=function(){rbIpc('newtab');};
document.getElementById('incognitobtn').onclick=function(){rbIpc('incognito');};
var findtext=document.getElementById('findtext');
findtext.addEventListener('input',function(){rbIpc('find\t'+findtext.value);});
findtext.addEventListener('keydown',function(e){if(e.key==='Enter'){rbIpc('findnext');}else if(e.key==='Escape'){rbIpc('findtoggle');}});
document.getElementById('findnext').onclick=function(){rbIpc('findnext');};
document.getElementById('findclose').onclick=function(){rbIpc('findtoggle');};
var rbSeen={};
window.rbTabs=function(tabs){var c=document.getElementById('tabs');var seen={};(tabs||[]).forEach(function(t){seen['t'+t.id]=true;});var fresh=[];(tabs||[]).forEach(function(t){if(!rbSeen['t'+t.id])fresh.push(t.id);});rbSeen=seen;c.innerHTML='';function favEl(t){if(t.loading){var s=document.createElement('span');s.className='spin';return s;}if(t.fav){var img=document.createElement('img');img.className='tabfav';img.src=t.fav;img.alt='';img.draggable=false;return img;}if(t.tile){var d=document.createElement('span');d.className='tile';d.style.background=t.tile.c;d.textContent=t.tile.l;return d;}return null;}(tabs||[]).forEach(function(t){var b=document.createElement('button');b.className='tab'+(t.a?' active':'')+(t.inc?' incognito':'')+(fresh.indexOf(t.id)>=0?' tab-in':'');b.setAttribute('role','tab');b.setAttribute('aria-selected',t.a?'true':'false');b.title=t.t;var f=favEl(t);if(f)b.appendChild(f);var s=document.createElement('span');s.className='tabtitle';s.textContent=t.t;b.appendChild(s);if(t.aud){var au=document.createElement('span');au.className='aud'+(t.mut?' muted':'');au.setAttribute('role','button');au.setAttribute('aria-label','Toggle tab sound');au.title='Toggle sound';au.innerHTML='<svg class="ic"><use href="#i-vol'+(t.mut?'x':'')+'"/></svg>';au.onclick=function(e){e.stopPropagation();rbIpc('tabmute\t'+t.id);};b.appendChild(au);}var x=document.createElement('span');x.className='tabclose';x.innerHTML='<svg class="ic"><use href="#i-x"/></svg>';x.title='Close tab';x.setAttribute('aria-label','Close tab');x.onclick=function(e){e.stopPropagation();var reduce=window.matchMedia&&matchMedia('(prefers-reduced-motion: reduce)').matches;if(reduce){rbIpc('closetab\t'+t.id);return;}b.classList.add('closing');setTimeout(function(){rbIpc('closetab\t'+t.id);},130);};b.appendChild(x);b.onclick=function(){rbIpc('tab\t'+t.id);};c.appendChild(b);});};
window.rbAddr=function(u){if(document.activeElement!==addr){addr.value=u||'';}};
window.rbStar=function(b){var s=document.getElementById('star');s.classList.toggle('on',!!b);s.setAttribute('aria-pressed',b?'true':'false');};
window.rbZoom=function(p){document.getElementById('zoomlabel').textContent=p+'%';};
window.rbFind=function(v){document.getElementById('findbar').hidden=!v;document.body.classList.toggle('find-open',!!v);};
window.rbTheme=function(n){var h=document.documentElement;if(h.dataset.theme===n)return;var reduce=window.matchMedia&&matchMedia('(prefers-reduced-motion: reduce)').matches;if(!reduce)h.classList.add('theming');h.dataset.theme=n;if(!reduce)setTimeout(function(){h.classList.remove('theming');},280);};
window.rbLoading=function(v){var lb=document.getElementById('loadbar');lb.classList.toggle('on',!!v);lb.setAttribute('aria-hidden',v?'false':'true');};
window.rbHistory=function(h){var p=document.getElementById('panel');p.innerHTML='';function sec(name,items){var hd=document.createElement('div');hd.className='psec';hd.textContent=name;p.appendChild(hd);if(!items||!items.length){var d=document.createElement('div');d.className='pempty';d.textContent='(empty)';p.appendChild(d);} (items||[]).forEach(function(it){var b=document.createElement('button');b.className='prow';var t=document.createElement('span');t.className='ptitle';t.textContent=it.t||it.u;b.appendChild(t);var u=document.createElement('span');u.className='purl';u.textContent=it.u;b.appendChild(u);b.onclick=function(){rbIpc('go\t'+it.u);};p.appendChild(b);});}sec('Bookmarks',h.bookmarks);sec('History',h.history);p.hidden=false;};
window.rbDownloads=function(items){var p=document.getElementById('dlpanel');p.innerHTML='';var hd=document.createElement('div');hd.className='psec';hd.textContent='Downloads';p.appendChild(hd);var clr=document.createElement('button');clr.className='tbtn wide';clr.textContent='Clear finished';clr.onclick=function(){rbIpc('dlclear');};p.appendChild(clr);if(!items||!items.length){var d=document.createElement('div');d.className='pempty';d.textContent='(no downloads yet)';p.appendChild(d);} (items||[]).forEach(function(it){var row=document.createElement('div');row.className='prow';var t=document.createElement('span');t.className='ptitle';t.textContent=it.t;row.appendChild(t);var s=document.createElement('span');s.className='purl';s.textContent=it.s+(it.sz?' \u00B7 '+it.sz:'');row.appendChild(s);function btn(label,msg){var b=document.createElement('button');b.className='tbtn wide';b.textContent=label;b.onclick=function(){rbIpc(msg);};row.appendChild(b);}if(it.held){btn('Keep anyway','dlkeep\t'+it.id);btn('Discard','dldiscard\t'+it.id);}if(it.complete){btn('Open','dlopen\t'+it.id);btn('Folder','dlfolder\t'+it.id);}p.appendChild(row);});p.hidden=false;};
window.rbDownloadsHide=function(){document.getElementById('dlpanel').hidden=true;};
window.rbShieldState=function(d){var b=document.getElementById('shieldbtn');if(!b||!d)return;b.classList.toggle('down',!!d.down);b.title=d.down?'Shields down for this site':'Shields up for this site';};
window.rbShields=function(d){var p=document.getElementById('shieldpanel');if(!p||!d||!d.host)return;p.innerHTML='';
var head=document.createElement('div');head.className='shead';
var ic=document.createElement('span');ic.className='sic';ic.innerHTML='<svg class="ic"><use href="#i-shield"/></svg>';head.appendChild(ic);
var hn=document.createElement('span');hn.className='sp';hn.textContent=d.host;head.appendChild(hn);
var lab=document.createElement('label');lab.className='switch';lab.title='Shields for this site';
var inp=document.createElement('input');inp.type='checkbox';inp.checked=!d.down;inp.setAttribute('aria-label','Shields for this site');
inp.onchange=function(){rbIpc('shieldtoggle');};
var tr=document.createElement('span');tr.className='track';lab.appendChild(inp);lab.appendChild(tr);head.appendChild(lab);p.appendChild(head);
var sub=document.createElement('div');sub.className='ssub';sub.textContent=d.down?'Shields down for this site':'Shields up for this site';p.appendChild(sub);
function stat(label,val){var st=document.createElement('div');st.className='sstat';var bn=document.createElement('b');bn.textContent=val;st.appendChild(bn);st.appendChild(document.createTextNode(' '+label));p.appendChild(st);}
stat('network requests blocked on this page',d.net||0);
stat('cosmetic filters applied',d.cosmetic||0);
if(d.yt)stat('YouTube ad placements stripped',d.yt);
if(d.recent&&d.recent.length){var rh=document.createElement('div');rh.className='snote';rh.textContent='Recently blocked:';p.appendChild(rh);d.recent.forEach(function(r){var row=document.createElement('div');row.className='sev';row.textContent=r.h+' \u00B7 '+r.t+' \u00B7 '+r.s;p.appendChild(row);});}
var tot=document.createElement('div');tot.className='snote';tot.textContent=d.total+' verified network blocks all time ('+(d.session||0)+' this session). Per-page counts include only blocks attributable to this page.';p.appendChild(tot);
if(d.lists_text){var lt=document.createElement('div');lt.className='snote';lt.textContent='Lists: '+d.lists_text;p.appendChild(lt);}
if(d.jserr){var je=document.createElement('div');je.className='snote';je.textContent='Page script errors seen: '+d.jserr+' (diagnostics)';p.appendChild(je);}
if(!d.on){var off=document.createElement('div');off.className='snote';off.textContent='The blocker is off - turn it on in Settings.';p.appendChild(off);}
var note=document.createElement('div');note.className='snote';note.textContent='If this site seems broken, try Shields down.';p.appendChild(note);
var adv=document.createElement('button');adv.className='sadv';adv.innerHTML='<svg class="ic"><use href="#i-settings"/></svg>';var as=document.createElement('span');as.textContent='Advanced options';adv.appendChild(as);var ch=document.createElement('span');ch.textContent='>';adv.appendChild(ch);adv.onclick=function(){rbIpc('settings');};p.appendChild(adv);
var sb0=document.getElementById('shieldbtn');if(sb0)sb0.setAttribute('aria-expanded','true');
p.hidden=false;};
window.rbShieldsHide=function(){var p=document.getElementById('shieldpanel');if(p)p.hidden=true;var sb=document.getElementById('shieldbtn');if(sb)sb.setAttribute('aria-expanded','false');};
window.rbMediaBtn=function(d){var b=document.getElementById('mediabtn');if(b)b.hidden=!((d&&d.items)||[]).length;};
window.rbMedia=function(d){var b=document.getElementById('mediabtn');var items=(d&&d.items)||[];if(b)b.hidden=!items.length;
var p=document.getElementById('mediapanel');if(!p)return;
if(!d||!d.open||!items.length){p.hidden=true;return;}
p.innerHTML='';
items.forEach(function(it){
var row=document.createElement('div');row.className='mrow';
var tt=document.createElement('span');tt.className='mtitle';tt.textContent=it.t||'Tab';row.appendChild(tt);
function mbtn(icon,act,label){var btn=document.createElement('button');btn.className='mbtn';btn.setAttribute('aria-label',label);btn.title=label;btn.innerHTML='<svg class="ic"><use href="#i-'+icon+'"/></svg>';btn.onclick=function(){rbIpc('mediacmd\t'+it.id+'\t'+act);};return btn;}
row.appendChild(mbtn(it.playing?'pause':'play','playpause','Play or pause'));
var vol=document.createElement('input');vol.type='range';vol.min='0';vol.max='100';vol.className='mvol';vol.value=it.vol;vol.setAttribute('aria-label','Volume');
vol.oninput=function(){rbIpc('mediacmd\t'+it.id+'\tvolume\t'+vol.value);};
row.appendChild(vol);
row.appendChild(mbtn(it.muted?'volx':'vol','mutetoggle','Mute or unmute'));
p.appendChild(row);});
p.hidden=false;};
window.rbHistoryHide=function(){document.getElementById('panel').hidden=true;};
window.rbFocusAddr=function(){addr.focus();addr.select();};
window.addEventListener('load',function(){rbIpc('ready');});
</script></body></html>"###;

/// Floating-panel page hosted by the reusable native popup webview. Same
/// container ids and renderer functions as the in-chrome panels so
/// `refresh_chrome` can evaluate the same panel scripts into either
/// webview. The popup window is opaque (no transparency): the page
/// background is the panel surface color.
const PANEL_HTML: &str = r###"<!doctype html><html lang="en" data-theme="light"><head><meta charset="utf-8"><style>
:root{--fg:#201a15;--fg-dim:#6b6259;--fg-faint:#7d6f61;--border:#e3dccd;--hover:#f3eee3;--press:#eae2d0;--accent:#c14e08;--panel:#fffdf8;--focus:#c14e08}
html[data-theme="dark"]{--fg:#f2ead9;--fg-dim:#b3a893;--fg-faint:#8f8672;--border:#3d362c;--hover:#2e2822;--press:#3b342b;--accent:#ff8a3d;--panel:#262019;--focus:#ff8a3d}
html,body{height:100%}
body{margin:0;background:var(--panel);color:var(--fg);font-family:'Segoe UI',system-ui,sans-serif;border:1px solid var(--border);box-sizing:border-box;overflow:hidden}
#panel,#dlpanel{height:100%;overflow-y:auto;padding:10px 16px 16px;box-sizing:border-box}
.pop{height:100%;overflow-y:auto;padding:14px 16px;box-sizing:border-box}
.pop:not([hidden]),#panel:not([hidden]),#dlpanel:not([hidden]){animation:panelIn .18s ease-out both}
@keyframes panelIn{from{opacity:0;transform:translateY(-4px)}to{opacity:1;transform:none}}
.ic{width:16px;height:16px;stroke:currentColor;fill:none;stroke-width:2.25;stroke-linecap:round;stroke-linejoin:round;display:block}
.tbtn{flex:0 0 auto;width:32px;height:32px;border:none;border-radius:50%;background:transparent;font-size:16px;color:var(--fg-dim);cursor:pointer;display:inline-flex;align-items:center;justify-content:center;transition:background-color .12s ease-out,color .12s ease-out,transform .15s ease-out}
.tbtn:hover{background:var(--hover);color:var(--fg)}
.tbtn:active{transform:scale(.96)}
.tbtn.wide{width:auto;border-radius:16px;padding:0 12px;font-size:13px}
.tbtn:focus-visible,.prow:focus-visible{outline:2px solid var(--focus);outline-offset:2px}
.psec{font-size:12px;font-weight:600;color:var(--fg-dim);margin:10px 0 4px}
.pempty{font-size:13px;color:var(--fg-faint);padding:2px 4px}
.prow{display:flex;gap:10px;width:100%;text-align:left;border:none;background:transparent;padding:6px 8px;border-radius:8px;cursor:pointer;font-size:13px;color:var(--fg);transition:background-color .12s ease-out}
.prow:hover{background:var(--hover)}
.prow:active{background:var(--press)}
.ptitle{flex:0 1 auto;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--fg)}
.purl{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--fg-faint)}
.shead{display:flex;align-items:center;gap:10px;font-weight:600;font-size:15px}
.shead .sic{display:flex;color:var(--accent)}
.shead .sp{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.ssub{color:var(--fg-dim);font-size:12.5px;margin:3px 0 12px 30px}
.sstat{background:var(--hover);border-radius:10px;padding:10px 12px;font-size:13.5px;text-align:center;margin-bottom:10px}
.sstat b{font-size:16px}
.sev{font-size:12px;color:var(--fg-dim);padding:2px 2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.snote{color:var(--fg-dim);font-size:12px;line-height:1.5;text-align:center;margin-top:8px}
.sadv{display:flex;align-items:center;gap:8px;width:100%;padding:10px 2px 2px;background:none;border:none;border-top:1px solid var(--border);color:var(--fg);font-size:13px;cursor:pointer;margin-top:12px;text-align:left}
.sadv:hover{background:var(--hover)}
.sadv span:first-of-type{flex:1}
.switch{position:relative;display:inline-block;width:44px;height:24px;flex:0 0 auto}
.switch input{opacity:0;position:absolute;inset:0;width:100%;height:100%;margin:0;cursor:pointer;z-index:1}
.switch .track{position:absolute;inset:0;border-radius:12px;background:var(--press);transition:background-color .15s ease-out;cursor:pointer}
.switch .track::after{content:'';position:absolute;left:3px;top:3px;width:18px;height:18px;border-radius:50%;background:#ffffff;box-shadow:0 1px 3px rgba(0,0,0,.3);transition:transform .15s ease-out}
.switch input:checked+.track{background:var(--accent)}
.switch input:checked+.track::after{transform:translateX(20px)}
.switch input:focus-visible+.track{outline:2px solid var(--focus);outline-offset:2px}
.mrow{display:flex;align-items:center;gap:10px;padding:8px 0;border-bottom:1px solid var(--border)}
.mrow:last-child{border-bottom:none}
.mtitle{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:13px}
.mbtn{flex:0 0 auto;width:30px;height:30px;border:none;border-radius:50%;background:transparent;color:var(--fg);display:flex;align-items:center;justify-content:center;cursor:pointer;padding:0;transition:background-color .12s ease-out}
.mbtn:hover{background:var(--hover)}
.mvol{flex:0 0 110px;accent-color:var(--accent)}
#suggestbox{height:100%;overflow-y:auto;padding:6px;box-sizing:border-box}
.sugg{display:flex;align-items:center;gap:10px;width:100%;text-align:left;border:none;background:transparent;padding:7px 9px;border-radius:9px;cursor:pointer;font-size:13px;color:var(--fg);font-family:inherit}
.sugg:hover{background:var(--hover)}
.sugg.sel{background:var(--press)}
.sugg .ic{color:var(--fg-faint)}
.sugg.sel .ic{color:var(--accent)}
@media (prefers-reduced-motion: reduce){.pop:not([hidden]),#panel:not([hidden]),#dlpanel:not([hidden]){animation:none}.switch .track,.switch .track::after{transition:none}.tbtn:active{transform:none}}
</style></head><body>
<svg width="0" height="0" style="position:absolute" aria-hidden="true"><symbol id="i-back" viewBox="0 0 24 24"><path d="m15 18-6-6 6-6"/></symbol><symbol id="i-fwd" viewBox="0 0 24 24"><path d="m9 18 6-6-6-6"/></symbol><symbol id="i-reload" viewBox="0 0 24 24"><path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/></symbol><symbol id="i-home" viewBox="0 0 24 24"><path d="M15 21v-8a1 1 0 0 0-1-1h-4a1 1 0 0 0-1 1v8"/><path d="M3 10a2 2 0 0 1 .709-1.528l7-5.999a2 2 0 0 1 2.582 0l7 5.999A2 2 0 0 1 21 10v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></symbol><symbol id="i-star" viewBox="0 0 24 24"><path d="M11.525 2.295a.53.53 0 0 1 .95 0l2.31 4.679a2.123 2.123 0 0 0 1.595 1.16l5.166.756a.53.53 0 0 1 .294.904l-3.736 3.638a2.123 2.123 0 0 0-.611 1.878l.882 5.14a.53.53 0 0 1-.771.56l-4.618-2.428a2.122 2.122 0 0 0-1.973 0L6.396 21.01a.53.53 0 0 1-.77-.56l.881-5.139a2.122 2.122 0 0 0-.611-1.879L2.16 9.795a.53.53 0 0 1 .294-.906l5.165-.755a2.122 2.122 0 0 0 1.597-1.16z"/></symbol><symbol id="i-history" viewBox="0 0 24 24"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/></symbol><symbol id="i-find" viewBox="0 0 24 24"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></symbol><symbol id="i-dl" viewBox="0 0 24 24"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/><path d="M12 15V3"/></symbol><symbol id="i-settings" viewBox="0 0 24 24"><path d="M21 4h-7"/><path d="M10 4H3"/><path d="M21 12h-9"/><path d="M8 12H3"/><path d="M21 20h-5"/><path d="M12 20H3"/><path d="M14 2v4"/><path d="M8 10v4"/><path d="M16 18v4"/></symbol><symbol id="i-plus" viewBox="0 0 24 24"><path d="M5 12h14"/><path d="M12 5v14"/></symbol><symbol id="i-minus" viewBox="0 0 24 24"><path d="M5 12h14"/></symbol><symbol id="i-x" viewBox="0 0 24 24"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></symbol><symbol id="i-incognito" viewBox="0 0 24 24"><circle cx="6" cy="15" r="4"/><circle cx="18" cy="15" r="4"/><path d="M14 15a2 2 0 0 0-2-2 2 2 0 0 0-2 2"/><path d="M2.5 13 5 7c.7-1.3 1.4-2 3-2"/><path d="M21.5 13 19 7c-.7-1.3 1.5-2-3-2"/><symbol id="i-shield" viewBox="0 0 24 24"><path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/></symbol><symbol id="i-vol" viewBox="0 0 24 24"><path d="M11 5 6 9H2v6h4l5 4V5Z"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></symbol><symbol id="i-volx" viewBox="0 0 24 24"><path d="M11 5 6 9H2v6h4l5 4V5Z"/><path d="m22 9-6 6"/><path d="m16 9 6 6"/></symbol><symbol id="i-music" viewBox="0 0 24 24"><path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/></symbol><symbol id="i-play" viewBox="0 0 24 24"><path d="m6 4 14 8-14 8z"/></symbol><symbol id="i-pause" viewBox="0 0 24 24"><path d="M9 4v16"/><path d="M15 4v16"/></symbol></svg>
<div id="panel" hidden></div>
<div id="dlpanel" hidden></div>
<div id="shieldpanel" class="pop" hidden></div>
<div id="mediapanel" class="pop" hidden></div>
<div id="suggestbox" hidden></div>
<script>
function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
window.rbHistory=function(h){var p=document.getElementById('panel');p.innerHTML='';function sec(name,items){var hd=document.createElement('div');hd.className='psec';hd.textContent=name;p.appendChild(hd);if(!items||!items.length){var d=document.createElement('div');d.className='pempty';d.textContent='(empty)';p.appendChild(d);} (items||[]).forEach(function(it){var b=document.createElement('button');b.className='prow';var t=document.createElement('span');t.className='ptitle';t.textContent=it.t||it.u;b.appendChild(t);var u=document.createElement('span');u.className='purl';u.textContent=it.u;b.appendChild(u);b.onclick=function(){rbIpc('go\t'+it.u);};p.appendChild(b);});}sec('Bookmarks',h.bookmarks);sec('History',h.history);p.hidden=false;};
window.rbHistoryHide=function(){document.getElementById('panel').hidden=true;};
window.rbDownloads=function(items){var p=document.getElementById('dlpanel');p.innerHTML='';var hd=document.createElement('div');hd.className='psec';hd.textContent='Downloads';p.appendChild(hd);var clr=document.createElement('button');clr.className='tbtn wide';clr.textContent='Clear finished';clr.onclick=function(){rbIpc('dlclear');};p.appendChild(clr);if(!items||!items.length){var d=document.createElement('div');d.className='pempty';d.textContent='(no downloads yet)';p.appendChild(d);} (items||[]).forEach(function(it){var row=document.createElement('div');row.className='prow';var t=document.createElement('span');t.className='ptitle';t.textContent=it.t;row.appendChild(t);var s=document.createElement('span');s.className='purl';s.textContent=it.s+(it.sz?' \u00B7 '+it.sz:'');row.appendChild(s);function btn(label,msg){var b=document.createElement('button');b.className='tbtn wide';b.textContent=label;b.onclick=function(){rbIpc(msg);};row.appendChild(b);}if(it.held){btn('Keep anyway','dlkeep\t'+it.id);btn('Discard','dldiscard\t'+it.id);}if(it.complete){btn('Open','dlopen\t'+it.id);btn('Folder','dlfolder\t'+it.id);}p.appendChild(row);});p.hidden=false;};
window.rbDownloadsHide=function(){document.getElementById('dlpanel').hidden=true;};
window.rbShields=function(d){var p=document.getElementById('shieldpanel');if(!p||!d||!d.host)return;p.innerHTML='';
var head=document.createElement('div');head.className='shead';
var ic=document.createElement('span');ic.className='sic';ic.innerHTML='<svg class="ic"><use href="#i-shield"/></svg>';head.appendChild(ic);
var hn=document.createElement('span');hn.className='sp';hn.textContent=d.host;head.appendChild(hn);
var lab=document.createElement('label');lab.className='switch';lab.title='Shields for this site';
var inp=document.createElement('input');inp.type='checkbox';inp.checked=!d.down;inp.setAttribute('aria-label','Shields for this site');
inp.onchange=function(){rbIpc('shieldtoggle');};
var tr=document.createElement('span');tr.className='track';lab.appendChild(inp);lab.appendChild(tr);head.appendChild(lab);p.appendChild(head);
var sub=document.createElement('div');sub.className='ssub';sub.textContent=d.down?'Shields down for this site':'Shields up for this site';p.appendChild(sub);
function stat(label,val){var st=document.createElement('div');st.className='sstat';var bn=document.createElement('b');bn.textContent=val;st.appendChild(bn);st.appendChild(document.createTextNode(' '+label));p.appendChild(st);}
stat('network requests blocked on this page',d.net||0);
stat('cosmetic filters applied',d.cosmetic||0);
if(d.yt)stat('YouTube ad placements stripped',d.yt);
if(d.recent&&d.recent.length){var rh=document.createElement('div');rh.className='snote';rh.textContent='Recently blocked:';p.appendChild(rh);d.recent.forEach(function(r){var row=document.createElement('div');row.className='sev';row.textContent=r.h+' \u00B7 '+r.t+' \u00B7 '+r.s;p.appendChild(row);});}
var tot=document.createElement('div');tot.className='snote';tot.textContent=d.total+' verified network blocks all time ('+(d.session||0)+' this session). Per-page counts include only blocks attributable to this page.';p.appendChild(tot);
if(d.lists_text){var lt=document.createElement('div');lt.className='snote';lt.textContent='Lists: '+d.lists_text;p.appendChild(lt);}
if(d.jserr){var je=document.createElement('div');je.className='snote';je.textContent='Page script errors seen: '+d.jserr+' (diagnostics)';p.appendChild(je);}
if(!d.on){var off=document.createElement('div');off.className='snote';off.textContent='The blocker is off - turn it on in Settings.';p.appendChild(off);}
var note=document.createElement('div');note.className='snote';note.textContent='If this site seems broken, try Shields down.';p.appendChild(note);
var adv=document.createElement('button');adv.className='sadv';adv.innerHTML='<svg class="ic"><use href="#i-settings"/></svg>';var as=document.createElement('span');as.textContent='Advanced options';adv.appendChild(as);var ch=document.createElement('span');ch.textContent='>';adv.appendChild(ch);adv.onclick=function(){rbIpc('settings');};p.appendChild(adv);
var sb0=document.getElementById('shieldbtn');if(sb0)sb0.setAttribute('aria-expanded','true');
p.hidden=false;};
window.rbShieldsHide=function(){var p=document.getElementById('shieldpanel');if(p)p.hidden=true;var sb=document.getElementById('shieldbtn');if(sb)sb.setAttribute('aria-expanded','false');};
window.rbMedia=function(d){var items=(d&&d.items)||[];
var p=document.getElementById('mediapanel');if(!p)return;
if(!d||!d.open||!items.length){p.hidden=true;return;}
p.innerHTML='';
items.forEach(function(it){
var row=document.createElement('div');row.className='mrow';
var tt=document.createElement('span');tt.className='mtitle';tt.textContent=it.t||'Tab';row.appendChild(tt);
function mbtn(icon,act,label){var btn=document.createElement('button');btn.className='mbtn';btn.setAttribute('aria-label',label);btn.title=label;btn.innerHTML='<svg class="ic"><use href="#i-'+icon+'"/></svg>';btn.onclick=function(){rbIpc('mediacmd\t'+it.id+'\t'+act);};return btn;}
row.appendChild(mbtn(it.playing?'pause':'play','playpause','Play or pause'));
var vol=document.createElement('input');vol.type='range';vol.min='0';vol.max='100';vol.className='mvol';vol.value=it.vol;vol.setAttribute('aria-label','Volume');
vol.oninput=function(){rbIpc('mediacmd\t'+it.id+'\tvolume\t'+vol.value);};
row.appendChild(vol);
row.appendChild(mbtn(it.muted?'volx':'vol','mutetoggle','Mute or unmute'));
p.appendChild(row);});
p.hidden=false;};
window.rbPanelKind=function(k){try{var all=['panel','dlpanel','shieldpanel','mediapanel','suggestbox'];for(var i=0;i<all.length;i++){var e=document.getElementById(all[i]);if(e)e.hidden=true;}var map={history:'panel',downloads:'dlpanel',shields:'shieldpanel',media:'mediapanel',suggest:'suggestbox'};var t=document.getElementById(map[k]||'');if(t)t.hidden=false;}catch(e){}};
var sugItems=[],sugSelNow=-1;
function rbSugPaint(sel){sugSelNow=sel;var box=document.getElementById('suggestbox');if(!box)return;box.innerHTML='';sugItems.forEach(function(it,i){var b=document.createElement('button');b.type='button';b.className='sugg'+(i===sel?' sel':'');b.id='sugopt'+i;b.setAttribute('role','option');b.setAttribute('aria-selected',i===sel?'true':'false');var ic=document.createElement('span');ic.innerHTML='<svg class="ic"><use href="#i-'+(it.k==='bookmark'?'star':it.k==='history'?'history':'find')+'"/></svg>';b.appendChild(ic);var t=document.createElement('span');t.className='ptitle';t.textContent=it.t||it.u;b.appendChild(t);var u=document.createElement('span');u.className='purl';u.textContent=it.u;b.appendChild(u);b.addEventListener('mousedown',function(e){e.preventDefault();rbIpc('go\t'+it.u);});box.appendChild(b);});}
window.rbSugShow=function(d){try{if(!d)return;sugItems=d.items||[];rbSugPaint(-1);}catch(e){}};
window.rbSugSel=function(n){try{rbSugPaint(n);}catch(e){}};
window.rbSugRemote=function(d){try{if(!d)return;(d.items||[]).forEach(function(it){if(!sugItems.some(function(x){return x.u===it.u;}))sugItems.push(it);});if(sugItems.length>8)sugItems=sugItems.slice(0,8);rbSugPaint(sugSelNow);}catch(e){}};
document.addEventListener('keydown',function(e){if(e.key==='Escape'){rbIpc('panelclose');}});
</script></body></html>"###;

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
        let html = super::newtab_html(&store, "dark", &favicons, true);
        assert!(!html.contains("bm.example"));
        assert!(!html.contains("recent.example"));
        assert!(!html.contains("shortcut.example"));
        assert!(html.contains("var S=[]"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
