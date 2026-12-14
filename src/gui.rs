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
use tao::window::{Window, WindowBuilder};
use wry::dpi::{PhysicalPosition, PhysicalSize};

use wry::{PageLoadEvent, ProxyConfig, ProxyEndpoint, Rect, WebView, WebViewBuilder};

use crate::core;
use crate::favicon;
use crate::lists;
use crate::store::{Settings, Store};

const ZOOMS: [u32; 9] = [50, 67, 80, 90, 100, 110, 125, 150, 200];
const TABS_AND_TOOLBAR_H: f64 = 82.0;
const FIND_BAR_H: f64 = 36.0;
const HISTORY_PANEL_H: f64 = 320.0;
const DL_PANEL_H: f64 = 320.0;
const SHIELDS_PANEL_H: f64 = 288.0;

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
}

enum UserEvent {
    Ipc { from: Source, msg: String },
    Navigated { tab: u64, url: String },
    PageLoad { tab: u64, started: bool },
    DownloadStarted { partial: PathBuf },
    DownloadCompleted { partial: PathBuf },
    DownloadFailed { url: String },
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
    page_blocked: u64,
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
    theme: &'static str,
    favicons: HashMap<String, String>,
    downloads: Vec<DownloadItem>,
    next_dl_id: u64,
    shared_downloads: SharedDownloads,
    debug: bool,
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
        theme,
        favicons: favicon::load_cache_map().into_iter().collect(),
        downloads: Vec::new(),
        next_dl_id: 1,
        shared_downloads: Arc::new(Mutex::new(HashMap::new())),
        debug: std::env::var_os("RUSTBRAVE_DEBUG").is_some(),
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
    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(user_event) => {
                if app.handle_user_event(user_event) {
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => app.on_resize(size.width, size.height),
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *control_flow = ControlFlow::Exit,
            _ => {}
        }
    })
}

impl App {
    fn init(&mut self, target: &EventLoopWindowTarget<UserEvent>) -> Result<(), String> {
        let window = WindowBuilder::new()
            .with_title("RustBrave")
            .with_window_icon(window_icon())
            .with_inner_size(TaoLogicalSize::new(1280.0, 800.0))
            .with_min_inner_size(TaoLogicalSize::new(640.0, 420.0))
            .build(target)
            .map_err(|e| format!("could not create window: {e}"))?;
        let inner = window.inner_size();
        self.phys_size = (f64::from(inner.width), f64::from(inner.height));
        self.scale = window.scale_factor();
        let proxy = self.proxy.clone();
        let mut chrome_builder = WebViewBuilder::new()
            .with_html(CHROME_HTML)
            .with_bounds(rect(0.0, 0.0, self.phys_size.0, self.chrome_h_phys()))
            .with_ipc_handler(move |req| {
                let _ = proxy.send_event(UserEvent::Ipc {
                    from: Source::Chrome,
                    msg: req.body().clone(),
                });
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
        TABS_AND_TOOLBAR_H
            + if self.find_visible { FIND_BAR_H } else { 0.0 }
            + if self.history_open {
                HISTORY_PANEL_H
            } else {
                0.0
            }
            + if self.downloads_open { DL_PANEL_H } else { 0.0 }
            + if self.shields_open {
                SHIELDS_PANEL_H
            } else {
                0.0
            }
            + if self.media_open {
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
        // Incognito new-tab pages show no bookmark chips: the normal
        // profile's list must not leak into a private context.
        let html = if incognito {
            newtab_html(&Store::load(&PathBuf::from("")), self.theme)
        } else {
            newtab_html(&self.store, self.theme)
        };
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let view = match build_tab(
            window,
            &self.proxy,
            self.shared_downloads.clone(),
            self.adblock_engine.clone(),
            self.proxy_port,
            self.shared_block.clone(),
            TabSpec {
                id,
                bounds,
                html,
                incognito,
            },
        ) {
            Ok(view) => view,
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
            page_blocked: 0,
        });
        self.active = self.tabs.len() - 1;
        self.apply_visibility();
        self.layout();
        self.refresh_chrome();
        self.eval_chrome("if(window.rbFocusAddr)window.rbFocusAddr();");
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
        let view = match build_tab(
            window,
            &self.proxy,
            self.shared_downloads.clone(),
            self.adblock_engine.clone(),
            self.proxy_port,
            self.shared_block.clone(),
            TabSpec {
                id,
                bounds,
                html,
                incognito: false,
            },
        ) {
            Ok(view) => view,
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
            page_blocked: 0,
        });
        self.active = self.tabs.len() - 1;
        self.apply_visibility();
        self.layout();
        self.refresh_chrome();
    }

    fn switch_to(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active {
            return;
        }
        self.active = idx;
        self.apply_visibility();
        self.refresh_chrome();
    }

    /// Returns true when the last tab was closed and the app must exit.
    fn close_tab_at(&mut self, idx: usize) -> bool {
        if idx >= self.tabs.len() {
            return false;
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
    }

    fn handle_user_event(&mut self, event: UserEvent) -> bool {
        match &event {
            UserEvent::Ipc { from, msg } => {
                let src = match from {
                    Source::Chrome => "chrome".to_string(),
                    Source::Tab(id) => format!("tab{id}"),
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
                tab.page_blocked = 0;
                tab.is_newtab = false;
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
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let is_active = self.active_tab().is_some_and(|t| t.id == id);
        let (url_changed, is_incognito) = match self.tabs.iter_mut().find(|t| t.id == id) {
            Some(tab) => {
                if tab.is_newtab {
                    return;
                }
                let changed = tab.url != url;
                tab.url = url.to_string();
                if !title.is_empty() {
                    tab.title = title.to_string();
                }
                (changed, tab.is_incognito)
            }
            None => return,
        };
        if core::should_record(is_incognito, url) {
            self.store.touch_title(url, title);
        }
        if is_active {
            if url_changed {
                self.apply_zoom();
            }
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
        let (cmd, rest) = msg.split_once('\t').map_or((msg, ""), |(c, r)| (c, r));
        match cmd {
            "page" => {
                if let Source::Tab(id) = from {
                    self.on_page(id, rest);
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
                let allowed = matches!(from, Source::Chrome)
                    || matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_newtab || t.is_settings));
                if allowed && !rest.trim().is_empty() {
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
            "media" => {
                if let Source::Tab(id) = from {
                    self.on_media(id, rest);
                }
                false
            }
            "pageblocks" => {
                if let Source::Tab(id) = from {
                    self.on_page_blocks(id, rest);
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
            "cleardata" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if from_settings {
                    self.clear_browsing_data(rest);
                }
                false
            }
            _ => {
                if !matches!(from, Source::Chrome) {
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
                        self.layout();
                        self.refresh_chrome();
                    }
                    "downloads" => {
                        self.downloads_open = !self.downloads_open;
                        if self.downloads_open {
                            self.history_open = false;
                            self.shields_open = false;
                            self.media_open = false;
                        }
                        self.layout();
                        self.refresh_chrome();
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
                        }
                        self.layout();
                        self.refresh_chrome();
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
                        }
                        self.layout();
                        self.refresh_chrome();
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

    /// Push blocker state into the page: cosmetic hide selectors for
    /// this URL plus the active flag the YouTube player-API strip
    /// checks on every fetch/XHR.
    fn apply_page_blocking(&self, id: u64, url: &str) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let Some(view) = &tab.view else {
            return;
        };
        let host = favicon::keyed_host(url);
        let (enabled, shields_off) = {
            let s = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            (s.enabled, s.shields_off.clone())
        };
        let active = enabled && !shields_off.iter().any(|h| h == &host);
        let selectors: Vec<String> = if active {
            let eng = core::lock_engine(&self.adblock_engine);
            let mut sels: Vec<String> = eng
                .url_cosmetic_resources(url)
                .hide_selectors
                .into_iter()
                .collect();
            sels.sort();
            sels.truncate(500);
            sels
        } else {
            Vec::new()
        };
        let _ = view.evaluate_script(&format!(
            "window.__rbAdblockActive={};if(window.__rbApplyCosmetic)window.__rbApplyCosmetic({});",
            active,
            js_json(&selectors)
        ));
    }

    fn on_page_blocks(&mut self, id: u64, rest: &str) {
        if let Ok(n) = rest.trim().parse::<u64>()
            && let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id)
        {
            tab.page_blocked = n.min(1_000_000);
            if self.shields_open {
                self.refresh_chrome();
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
        self.refresh_chrome();
        self.update_settings_pages();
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
        let (enabled, total, shields_off) = {
            let s = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            (s.enabled, s.total, s.shields_off.clone())
        };
        let (host, down, page) = match self.active_tab() {
            Some(tab) if !tab.is_newtab && !tab.is_settings => {
                let host = favicon::keyed_host(&tab.url);
                let down = shields_off.iter().any(|h| h == &host);
                (host, down, tab.page_blocked)
            }
            _ => (String::new(), false, 0),
        };
        serde_json::json!({
            "host": host,
            "down": down,
            "on": enabled,
            "page": page,
            "total": total,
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
        let is_active = self.active_tab().is_some_and(|t| t.id == id);
        if is_active {
            self.refresh_chrome();
        }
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
            scripts.push(format!("window.rbHistory({});", js_json(&payload)));
        } else {
            scripts.push("window.rbHistoryHide();".to_string());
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
            scripts.push(format!("window.rbDownloads({});", js_json(&items)));
        } else {
            scripts.push("window.rbDownloadsHide();".to_string());
        }
        let shield_state = self.shields_payload();
        scripts.push(format!(
            "window.rbShieldState&&rbShieldState({});",
            js_json(&shield_state)
        ));
        if self.shields_open {
            scripts.push(format!("window.rbShields({});", js_json(&shield_state)));
        } else {
            scripts.push("window.rbShieldsHide();".to_string());
        }
        scripts.push(format!(
            "window.rbMedia({});",
            js_json(&self.media_payload())
        ));
        let result = chrome.evaluate_script(&scripts.join("\n"));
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

fn build_tab(
    window: &Window,
    proxy: &EventLoopProxy<UserEvent>,
    shared: SharedDownloads,
    engine: crate::core::SharedEngine,
    proxy_port: Option<u16>,
    shared_block: crate::proxy::SharedBlock,
    spec: TabSpec,
) -> Result<WebView, String> {
    let TabSpec {
        id,
        bounds,
        html,
        incognito,
    } = spec;
    let nav_proxy = proxy.clone();
    let nav_engine = engine.clone();
    let nav_block = shared_block.clone();
    let ipc_proxy = proxy.clone();
    let load_proxy = proxy.clone();
    let mut builder = WebViewBuilder::new()
        .with_bounds(rect(bounds.0, bounds.1, bounds.2, bounds.3))
        .with_initialization_script(PAGE_SCRIPT)
        .with_on_page_load_handler(move |event, _url| {
            let started = matches!(event, PageLoadEvent::Started);
            let _ = load_proxy.send_event(UserEvent::PageLoad { tab: id, started });
        })
        .with_navigation_handler(move |url: String| {
            let blocked = {
                let (on, off) = {
                    let s = nav_block.lock().unwrap_or_else(|p| p.into_inner());
                    (s.enabled, s.shields_off.clone())
                };
                let eng = core::lock_engine(&nav_engine);
                matches!(
                    core::blocked_governed(&url, &eng, on, &off, Some(&url), "document"),
                    Ok(true)
                )
            };
            if blocked {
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
    builder.build_as_child(window).map_err(|e| {
        format!("could not create browser view (is the WebView2 Runtime installed?): {e}")
    })
}

fn newtab_html(store: &Store, theme: &str) -> String {
    let bookmarks: Vec<serde_json::Value> = store
        .bookmarks
        .iter()
        .rev()
        .take(24)
        .map(|b| serde_json::json!({"t": b.title, "u": b.url}))
        .collect();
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
    html.push_str(NEWTAB_TAIL);
    html
}

/// What the settings page needs to render its controls.
fn settings_payload(app: &App) -> serde_json::Value {
    app.flush_block_total();
    let lists: Vec<serde_json::Value> = lists::summaries()
        .iter()
        .map(|l| {
            serde_json::json!({
                "name": l.name,
                "ok": l.counts.is_ok(),
                "rules": l.counts.as_ref().map(|c| c.rules).unwrap_or(0),
                "skipped": l.counts.as_ref().map(|c| c.skipped).unwrap_or(0),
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
var rbEmpty=0,rbFavDone='',rbThemeName='light';
window.rbSetTheme=function(n){rbThemeName=n;var ov=document.getElementById('rb-error');if(ov){ov.style.background=(n==='dark')?'#202124':'#ffffff';ov.style.color=(n==='dark')?'#e8eaed':'#202124';}};
function rbFavExtract(){try{
if(!(location.href.indexOf('http')===0)||window.__rbNoFav)return;
var l=document.querySelector('link[rel~="icon"]');var u=l&&l.href||location.origin+'/favicon.ico';
if(!u||u.indexOf('data:')===0||u.indexOf('javascript:')===0){window.__rbNoFav=true;return;}
fetch(u).then(function(r){if(!r.ok)throw 0;return r.blob();}).then(function(b){
if(b.size>500000){window.__rbNoFav=true;return;}
var f=new FileReader();f.onload=function(){try{if(f.result&&f.result.length<700000)window.ipc.postMessage('fav\t'+f.result);}catch(e){}};f.readAsDataURL(b);}).catch(function(){});
}catch(e){}}
setInterval(function(){try{
var loc=location.href||'';
window.ipc.postMessage('page\t'+JSON.stringify({u:loc,t:document.title||''}));
if(document.readyState==='complete'&&loc!==rbFavDone){rbFavDone=loc;window.__rbNoFav=false;rbFavExtract();}
var ov=document.getElementById('rb-error');
if(loc.indexOf('http')===0&&document.body&&document.body.children.length===0){rbEmpty++;if(rbEmpty>=6&&!ov){var dark=(rbThemeName==='dark');var d=document.createElement('div');d.id='rb-error';d.style.cssText='position:fixed;inset:0;background:'+(dark?'#202124':'#ffffff')+';color:'+(dark?'#e8eaed':'#202124')+';font-family:Segoe UI,system-ui,sans-serif;display:flex;flex-direction:column;align-items:center;justify-content:center;z-index:2147483647;text-align:center;padding:24px';var h=document.createElement('h2');h.textContent='Cannot reach this page';d.appendChild(h);var p=document.createElement('p');p.textContent=loc;d.appendChild(p);var b=document.createElement('button');b.textContent='Retry';b.style.cssText='padding:10px 22px;border-radius:20px;border:none;background:#1a73e8;color:#ffffff;font-size:15px;cursor:pointer';b.onclick=function(){location.reload();};d.appendChild(b);document.body.appendChild(d);}}else{rbEmpty=0;if(ov)ov.remove();}
}catch(e){}},700);
window.addEventListener('keydown',function(e){try{if(!e.ctrlKey||e.altKey)return;var k=(e.key||'').toLowerCase();var m=null;if(k==='t')m='newtab';else if(k==='w')m='closetab';else if(k==='l')m='focusaddr';else if(k==='f')m='find';else if(k==='n'&&e.shiftKey)m='incognito';else if(k==='tab')m=e.shiftKey?'cycleprev':'cyclenext';if(m){e.preventDefault();window.ipc.postMessage('key\t'+m);}}catch(err){}});
var rbMediaLast='';function rbMediaScan(){try{
var els=document.querySelectorAll('audio,video'),playing=false,muted=true,vol=100,first=true;
for(var i=0;i<els.length;i++){var e=els[i];if(!e.paused&&!e.ended){if(first){muted=!!e.muted||e.volume===0;vol=Math.round(e.volume*100);first=false;}playing=true;}}
var title='';try{var md=window.navigator&&navigator.mediaSession&&navigator.mediaSession.metadata;if(md&&md.title)title=String(md.title);}catch(x){}
var s=JSON.stringify({p:playing?1:0,m:muted?1:0,v:vol,t:title});
if(s!==rbMediaLast){rbMediaLast=s;window.ipc.postMessage('media\t'+s);}
}catch(e){}}
try{var rbMo=new MutationObserver(function(){rbMediaScan();});var rbObs=function(){try{rbMo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}};if(document.documentElement)rbObs();else document.addEventListener('DOMContentLoaded',rbObs);}catch(e){}
['play','pause','volumechange','ended'].forEach(function(n){document.addEventListener(n,function(){rbMediaScan();},true);});
setInterval(rbMediaScan,1000);
var rbBlocked=0,rbSeen={};
function rbCount(u){try{var now=Date.now();if(rbSeen[u]&&now-rbSeen[u]<3000)return;rbSeen[u]=now;rbBlocked++;window.ipc.postMessage('pageblocks\t'+rbBlocked);}catch(e){}}
try{var rbPo=new PerformanceObserver(function(list){try{list.getEntries().forEach(function(en){if(en.transferSize===0&&en.decodedBodySize===0&&en.duration>0&&en.name.indexOf('http')===0){try{if(new URL(en.name).host!==location.host)rbCount(en.name);}catch(x){}}});}catch(e){}});rbPo.observe({type:'resource',buffered:true});}catch(e){}
document.addEventListener('error',function(ev){try{var t=ev.target;if(t&&(t.tagName==='IMG'||t.tagName==='SCRIPT'||t.tagName==='LINK')){var u=t.src||t.href||'';if(u.indexOf('http')===0&&new URL(u).host!==location.host)rbCount(u);}}catch(e){}},true);
window.__rbApplyCosmetic=function(sels){try{
var st=document.getElementById('rb-cosmetic');
if(!sels||!sels.length){if(st)st.remove();return;}
var css=sels.join(',')+'{display:none!important}';
var apply=function(){try{var el=document.getElementById('rb-cosmetic');if(!el){el=document.createElement('style');el.id='rb-cosmetic';(document.head||document.documentElement).appendChild(el);}el.textContent=css;}catch(e){}};
if(document.head)apply();else{var rbCo=new MutationObserver(function(){if(document.head){rbCo.disconnect();apply();}});try{rbCo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}document.addEventListener('DOMContentLoaded',function(){apply();},{once:true});}
}catch(e){}};
try{if(/(^|\.)youtube\.com$/.test(location.hostname)){
try{Object.defineProperty(window,'ytInitialPlayerResponse',{configurable:true,get:function(){return this.__rbYtResp;},set:function(v){try{if(v&&v.adPlacements){delete v.adPlacements;}}catch(e){}this.__rbYtResp=v;}});}catch(e){}
var rbOrigFetch=window.fetch;
if(rbOrigFetch){window.fetch=function(){var a=arguments,u='';try{u=String((a[0]&&a[0].url)||a[0]||'');}catch(e){}
var p=rbOrigFetch.apply(this,a);
if(window.__rbAdblockActive&&u.indexOf('/youtubei/')>=0){return p.then(function(res){try{return res.clone().json().then(function(j){try{if(j&&j.adPlacements){delete j.adPlacements;return new Response(JSON.stringify(j),{status:res.status,headers:{'Content-Type':'application/json'}});}}catch(e){}return res;},function(){return res;});}catch(e){return res;}});}
return p;};}
try{var rbXhrOpen=XMLHttpRequest.prototype.open,rbXhrSend=XMLHttpRequest.prototype.send;
XMLHttpRequest.prototype.open=function(m,u){try{this.__rbUrl=String(u||'');}catch(e){}return rbXhrOpen.apply(this,arguments);};
XMLHttpRequest.prototype.send=function(){var self=this;try{if(window.__rbAdblockActive&&self.__rbUrl&&self.__rbUrl.indexOf('/youtubei/')>=0&&(self.responseType===''||self.responseType==='text')){self.addEventListener('load',function(){try{var t=self.responseText;if(t&&t.indexOf('adPlacements')>=0){var j=JSON.parse(t);if(j&&j.adPlacements){delete j.adPlacements;var txt=JSON.stringify(j);Object.defineProperty(self,'responseText',{configurable:true,get:function(){return txt;}});}}}catch(e){}});}}catch(e){}return rbXhrSend.apply(this,arguments);};}
catch(e){}
}}catch(e){}
var rbWheelAcc=0,rbWheelTimer=0;
document.addEventListener('wheel',function(e){try{if(!e.ctrlKey)return;e.preventDefault();rbWheelAcc+=e.deltaY;if(rbWheelTimer)clearTimeout(rbWheelTimer);rbWheelTimer=setTimeout(function(){var a=rbWheelAcc;rbWheelAcc=0;if(a<=-40)window.ipc.postMessage('key\tzoomin');else if(a>=40)window.ipc.postMessage('key\tzoomout');},120);}catch(x){}},{capture:true,passive:false});
}catch(e){}"###;

const NEWTAB_CSS: &str = r###"<style>:root{--nt-bg:#f8f9fa;--nt-fg:#202124;--nt-dim:#5f6368;--nt-border:#dadce0;--nt-hover:#e8f0fe;--nt-card:#ffffff;--nt-accent:#1a73e8;--nt-accent-h:#1765cc;--nt-accent-a:#1557b0;--nt-focus:#1a73e8}html[data-theme="dark"]{--nt-bg:#202124;--nt-fg:#e8eaed;--nt-dim:#9aa0a6;--nt-border:#3c4043;--nt-hover:#28303c;--nt-card:#292a2d;--nt-accent:#8ab4f8;--nt-accent-h:#aecbfa;--nt-accent-a:#8ab4f8;--nt-focus:#8ab4f8}body{margin:0;font-family:'Segoe UI',system-ui,sans-serif;background:var(--nt-bg);color:var(--nt-fg);display:flex;flex-direction:column;align-items:center;padding-top:15vh;transition:background-color .2s ease-out,color .2s ease-out}h1{font-size:46px;font-weight:600;margin:0 0 4px}.sub{color:var(--nt-dim);margin-bottom:28px}form{display:flex;width:min(640px,84vw)}input{flex:1;height:48px;border-radius:24px;border:1px solid var(--nt-border);padding:0 20px;font-size:16px;font-family:inherit;outline:none;background:transparent;color:var(--nt-fg);transition:border-color .12s ease-out,box-shadow .12s ease-out,background-color .12s ease-out}input:focus{border-color:var(--nt-focus);background:var(--nt-card);box-shadow:0 1px 6px rgba(32,33,36,.18)}button.go{margin-left:10px;height:48px;padding:0 22px;border-radius:24px;border:none;background:var(--nt-accent);color:#ffffff;font-size:15px;cursor:pointer;transition:background-color .12s ease-out,transform .15s ease-out}button.go:hover{background:var(--nt-accent-h)}button.go:active{background:var(--nt-accent-a);transform:scale(.96)}#marks{margin-top:34px;display:flex;flex-wrap:wrap;gap:10px;justify-content:center;width:min(760px,90vw)}.mark{border:1px solid var(--nt-border);background:var(--nt-card);border-radius:18px;padding:8px 16px;font-size:13px;cursor:pointer;color:var(--nt-fg);transition:background-color .12s ease-out,border-color .12s ease-out,transform .15s ease-out;animation:markIn .22s ease-out both}.mark:hover{background:var(--nt-hover)}.mark:active{transform:scale(.96)}.mark:focus-visible,button.go:focus-visible,input:focus-visible{outline:2px solid var(--nt-focus);outline-offset:2px}@keyframes markIn{from{opacity:0;transform:translateY(6px)}to{opacity:1;transform:none}}.logo{width:112px;height:112px;object-fit:contain;margin-bottom:2px;animation:markIn .22s ease-out both}@media (prefers-reduced-motion: reduce){button.go:active,.mark:active{transform:none}.mark,.logo{animation:none}}</style>"###;

const NEWTAB_BODY: &str = r###"<h1>RustBrave</h1><div class="sub">Fastest, lightest - private by default.</div><form id="f"><input id="q" placeholder="Search Google or enter a URL" autocomplete="off"><button class="go" type="submit">Search</button></form><div id="marks"></div>"###;

const NEWTAB_TAIL: &str = r###";function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
document.getElementById('f').onsubmit=function(e){e.preventDefault();rbIpc('go\t'+document.getElementById('q').value);};
(function(){var c=document.getElementById('marks');B.forEach(function(b,i){var btn=document.createElement('button');btn.className='mark';btn.textContent=b.t||b.u;btn.style.animationDelay=(i*30)+'ms';btn.onclick=function(){rbIpc('go\t'+b.u);};c.appendChild(btn);});})();
</script></body></html>"###;

const SETTINGS_CSS: &str = r###"<style>:root{--s-bg:#f8f9fa;--s-fg:#202124;--s-dim:#5f6368;--s-border:#dadce0;--s-card:#ffffff;--s-hover:#f1f3f4;--s-accent:#1a73e8;--s-accent-soft:#e8f0fe;--s-danger:#c5221f}html[data-theme="dark"]{--s-bg:#202124;--s-fg:#e8eaed;--s-dim:#9aa0a6;--s-border:#3c4043;--s-card:#292a2d;--s-hover:#3c4043;--s-accent:#8ab4f8;--s-accent-soft:#28303c;--s-danger:#f28b82}body{margin:0;padding:32px 6vw 48px;font-family:'Segoe UI',system-ui,sans-serif;background:var(--s-bg);color:var(--s-fg);transition:background-color .2s ease-out,color .2s ease-out}h1{font-size:30px;font-weight:600;margin:0 0 6px}.lead{color:var(--s-dim);font-size:14px;margin:0 0 26px}section{background:var(--s-card);border:1px solid var(--s-border);border-radius:12px;padding:18px 22px;margin-bottom:16px;max-width:860px;animation:secIn .24s ease-out both}section:nth-of-type(2){animation-delay:40ms}section:nth-of-type(3){animation-delay:80ms}section:nth-of-type(4){animation-delay:120ms}section:nth-of-type(5){animation-delay:160ms}h2{font-size:14px;font-weight:600;margin:0 0 12px;color:var(--s-fg)}.opt{display:inline-flex;align-items:center;gap:8px;border:1px solid var(--s-border);background:transparent;color:var(--s-fg);border-radius:18px;padding:8px 18px;font-size:13px;cursor:pointer;margin:0 10px 8px 0;transition:background-color .12s ease-out,border-color .12s ease-out,transform .15s ease-out}.opt:hover{background:var(--s-hover)}.opt:active{transform:scale(.97)}.opt.on{border-color:var(--s-accent);color:var(--s-accent);background:var(--s-accent-soft);font-weight:600}.opt:focus-visible{outline:2px solid var(--s-accent);outline-offset:2px}.note{color:var(--s-dim);font-size:13px;margin:8px 0 0;line-height:1.5}.lrow{display:flex;gap:12px;font-size:13px;padding:5px 2px;border-bottom:1px solid var(--s-border)}.lrow:last-child{border-bottom:none}.lname{font-weight:600}.lstat{color:var(--s-dim)}.kv{font-size:13px;color:var(--s-dim);margin:4px 0}.kv b{color:var(--s-fg);font-weight:600}@keyframes secIn{from{opacity:0;transform:translateY(8px)}to{opacity:1;transform:none}}.slogo{width:72px;height:72px;object-fit:contain;display:block;margin-bottom:12px}@media (prefers-reduced-motion: reduce){section{animation:none}.opt:active{transform:none}}</style>"###;

const SETTINGS_BODY: &str = r###"<h1>Settings</h1><p class="lead">RustBrave preferences - saved locally, applied immediately.</p>
<section><h2>Appearance</h2><div id="themes"></div></section>
<section><h2>Search engine</h2><div id="engines"></div></section>
<section><h2>Privacy</h2><div class="kv" id="blocking"></div><div id="listrows"></div><p class="note">Bundled starter lists live in the filters folder inside the RustBrave data directory - each .txt file there is one enabled list (add your own with list-add). Favicons are fetched by the sites' own pages and cached locally; nothing is sent to any RustBrave server.</p></section>
<section><h2>Clear browsing data</h2><div id="clears"></div><p class="note" id="cleared" hidden></p></section>
<section><h2>About</h2><img class="slogo" src="@@LOGO@@" alt="RustBrave logo"><div class="kv" id="about"></div></section>"###;

const SETTINGS_TAIL: &str = r###";function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
function opt(label,on){var b=document.createElement('button');b.className='opt'+(on?' on':'');b.textContent=label;return b;}
function render(d){document.getElementById('themes').innerHTML='';document.getElementById('engines').innerHTML='';document.getElementById('clears').innerHTML='';document.getElementById('listrows').innerHTML='';
[['light','Light'],['dark','Dark'],['system','Follow system']].forEach(function(p){var b=opt(p[1],d.theme===p[0]);b.onclick=function(){rbIpc('settheme\t'+p[0]);};document.getElementById('themes').appendChild(b);});
[['google','Google'],['duckduckgo','DuckDuckGo'],['brave','Brave Search']].forEach(function(p){var b=opt(p[1],d.engine===p[0]);b.onclick=function(){rbIpc('engine\t'+p[0]);};document.getElementById('engines').appendChild(b);});
var bl=document.getElementById('blocking');bl.innerHTML='';var btxt=document.createElement('span');btxt.innerHTML='Blocker <b>'+(d.blocker_on?'on':'off')+'</b> - '+d.lists.length+' list'+(d.lists.length===1?'':'s')+' loaded. Blocked <b>'+d.blocked_total+'</b> all time.';bl.appendChild(btxt);[['on','Blocker on'],['off','Blocker off']].forEach(function(p){var b=opt(p[1],(p[0]==='on')===!!d.blocker_on);b.onclick=function(){rbIpc('setblocker\t'+p[0]);};bl.appendChild(document.createTextNode(' '));bl.appendChild(b);});
(d.lists||[]).forEach(function(l){var row=document.createElement('div');row.className='lrow';var n=document.createElement('span');n.className='lname';n.textContent=l.name;row.appendChild(n);var s=document.createElement('span');s.className='lstat';s.textContent=l.ok?(l.rules+' rules, '+l.skipped+' skipped'):'unreadable';row.appendChild(s);document.getElementById('listrows').appendChild(row);});
[['history','History'],['downloads','Downloads list'],['favicons','Favicon cache']].forEach(function(p){var b=opt(p[1],false);b.onclick=function(){rbIpc('cleardata\t'+p[0]);};document.getElementById('clears').appendChild(b);});
document.getElementById('about').innerHTML='RustBrave <b>v'+d.version+'</b> &middot; engine <b>'+d.engine_name+'</b> &middot; executable <b>'+d.exe+'</b>';}
window.rbSettingsData=function(d){render(d);};
render(D);
</script></body></html>"###;

const CHROME_HTML: &str = r###"<!doctype html><html lang="en"><head><meta charset="utf-8"><style>
:root{--bg-chrome:#dee1e6;--toolbar:#ffffff;--fg:#202124;--fg-dim:#5f6368;--fg-faint:#80868b;--tab-bg:#c9ced6;--tab-hover:#d4d8de;--tab-active:#ffffff;--tab-fg:#3c4043;--inc-bg:#9a9dc0;--inc-hover:#a8abc9;--inc-active:#55587a;--border:#dadce0;--hover:#f1f3f4;--press:#e8eaed;--accent:#1a73e8;--accent-soft:#e8f0fe;--addr-bg:#f1f3f4;--panel:#ffffff;--focus:#1a73e8}
html[data-theme="dark"]{--bg-chrome:#202124;--toolbar:#292a2d;--fg:#e8eaed;--fg-dim:#9aa0a6;--fg-faint:#9aa0a6;--tab-bg:#3c4043;--tab-hover:#4a4d51;--tab-active:#292a2d;--tab-fg:#e8eaed;--inc-bg:#4a4d69;--inc-hover:#565a7a;--inc-active:#6b6f95;--border:#3c4043;--hover:#3c4043;--press:#4a4d51;--accent:#8ab4f8;--accent-soft:#28303c;--addr-bg:#3c4043;--panel:#292a2d;--focus:#8ab4f8}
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
#star.on{color:#f9ab00}
#star.on svg{fill:currentColor}
#findbtn.on{color:var(--accent);background:var(--accent-soft)}
#zoomlabel{font-size:12px;color:var(--fg-dim);min-width:38px;text-align:center;font-variant-numeric:tabular-nums}
#loadbar{position:absolute;left:0;right:0;bottom:-1px;height:3px;overflow:hidden;opacity:0;transition:opacity .15s ease-out;pointer-events:none;z-index:6}
#loadbar.on{opacity:1}
#loadbar::before{content:'';position:absolute;left:-40%;width:40%;height:100%;background:var(--accent);animation:loadslide 1s ease-in-out infinite}
@keyframes loadslide{to{left:110%}}
#findbar{display:flex;align-items:center;gap:6px;background:var(--toolbar);padding:5px 10px;flex:0 0 36px;box-sizing:border-box;border-bottom:1px solid var(--border);transition:background-color .22s ease-out}
#findtext{flex:1;height:26px;border:1px solid var(--border);border-radius:13px;padding:0 12px;font-size:13px;outline:none;background:transparent;color:var(--fg);transition:border-color .12s ease-out,box-shadow .12s ease-out}
#findtext:focus{border-color:var(--focus);box-shadow:0 0 0 2px rgba(138,180,248,.25)}
.pop{position:absolute;top:86px;right:8px;width:340px;max-width:94vw;background:var(--panel);border:1px solid var(--border);border-radius:14px;box-shadow:0 12px 36px rgba(15,17,21,.28);padding:14px 16px;z-index:8;box-sizing:border-box}
.pop:not([hidden]){animation:panelIn .18s ease-out both}
.shead{display:flex;align-items:center;gap:10px;font-weight:600;font-size:15px}
.shead .sic{display:flex;color:var(--accent)}
.shead .sp{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.ssub{color:var(--fg-dim);font-size:12.5px;margin:3px 0 12px 30px}
.sstat{background:var(--hover);border-radius:10px;padding:10px 12px;font-size:13.5px;text-align:center;margin-bottom:10px}
.sstat b{font-size:16px}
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
<div id="tabbar"><div id="tabs"></div><button id="newtabbtn" title="New tab" aria-label="New tab"><svg class="ic"><use href="#i-plus"/></svg></button><button id="incognitobtn" title="New incognito tab" aria-label="New incognito tab"><svg class="ic"><use href="#i-incognito"/></svg></button></div>
<div id="toolbar">
<button class="tbtn" id="back" title="Back" aria-label="Back"><svg class="ic"><use href="#i-back"/></svg></button>
<button class="tbtn" id="fwd" title="Forward" aria-label="Forward"><svg class="ic"><use href="#i-fwd"/></svg></button>
<button class="tbtn" id="reload" title="Reload" aria-label="Reload"><svg class="ic"><use href="#i-reload"/></svg></button>
<button class="tbtn" id="home" title="Home" aria-label="Home"><svg class="ic"><use href="#i-home"/></svg></button>
<div class="addrwrap"><input id="addr" placeholder="Search Google or enter a URL" autocomplete="off" spellcheck="false"><button id="shieldbtn" class="sbtn" title="Shields" aria-label="Shields"><svg class="ic"><use href="#i-shield"/></svg></button></div>
<button class="tbtn" id="mediabtn" title="Media" aria-label="Media" hidden><svg class="ic"><use href="#i-music"/></svg></button><button class="tbtn" id="star" title="Bookmark" aria-label="Bookmark"><svg class="ic"><use href="#i-star"/></svg></button>
<button class="tbtn" id="historybtn" title="History and bookmarks" aria-label="History and bookmarks"><svg class="ic"><use href="#i-history"/></svg></button>

<button class="tbtn" id="dlbtn" title="Downloads" aria-label="Downloads"><svg class="ic"><use href="#i-dl"/></svg></button>
<button class="tbtn" id="settingsbtn" title="Settings" aria-label="Settings"><svg class="ic"><use href="#i-settings"/></svg></button>
<button class="tbtn" id="zoomout" title="Zoom out" aria-label="Zoom out"><svg class="ic"><use href="#i-minus"/></svg></button>
<span id="zoomlabel">100%</span>
<button class="tbtn" id="zoomin" title="Zoom in" aria-label="Zoom in"><svg class="ic"><use href="#i-plus"/></svg></button>
</div>
<div id="findbar" hidden><input id="findtext" placeholder="Find in page" autocomplete="off"><button class="tbtn" id="findnext" title="Find next" aria-label="Find next"><svg class="ic"><use href="#i-fwd"/></svg></button><button class="tbtn" id="findclose" title="Close find" aria-label="Close find"><svg class="ic"><use href="#i-x"/></svg></button></div>
<div id="panel" hidden></div>
<div id="dlpanel" hidden></div>
<div id="shieldpanel" class="pop" hidden></div>
<div id="mediapanel" class="pop" hidden></div>
<div id="loadbar"></div>
<script>
var addr=document.getElementById('addr');
function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
addr.addEventListener('keydown',function(e){if(e.key==='Enter'){rbIpc('go\t'+addr.value);}});
document.addEventListener('keydown',function(e){try{if(e.ctrlKey&&!e.altKey){var k=(e.key||'').toLowerCase();if(k==='f'){e.preventDefault();rbIpc('findtoggle');}else if(k==='l'){e.preventDefault();addr.focus();addr.select();}}}catch(err){}});
document.getElementById('back').onclick=function(){rbIpc('back');};
document.getElementById('fwd').onclick=function(){rbIpc('forward');};
document.getElementById('reload').onclick=function(){rbIpc('reload');};
document.getElementById('home').onclick=function(){rbIpc('home');};
document.getElementById('star').onclick=function(){rbIpc('star');};
document.getElementById('historybtn').onclick=function(){rbIpc('history');};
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
findtext.addEventListener('keydown',function(e){if(e.key==='Enter'){rbIpc('findnext');}});
document.getElementById('findnext').onclick=function(){rbIpc('findnext');};
document.getElementById('findclose').onclick=function(){rbIpc('findtoggle');};
var rbSeen={};
window.rbTabs=function(tabs){var c=document.getElementById('tabs');var seen={};(tabs||[]).forEach(function(t){seen['t'+t.id]=true;});var fresh=[];(tabs||[]).forEach(function(t){if(!rbSeen['t'+t.id])fresh.push(t.id);});rbSeen=seen;c.innerHTML='';function favEl(t){if(t.loading){var s=document.createElement('span');s.className='spin';return s;}if(t.fav){var img=document.createElement('img');img.className='tabfav';img.src=t.fav;img.alt='';img.draggable=false;return img;}if(t.tile){var d=document.createElement('span');d.className='tile';d.style.background=t.tile.c;d.textContent=t.tile.l;return d;}return null;}(tabs||[]).forEach(function(t){var b=document.createElement('button');b.className='tab'+(t.a?' active':'')+(t.inc?' incognito':'')+(fresh.indexOf(t.id)>=0?' tab-in':'');var f=favEl(t);if(f)b.appendChild(f);var s=document.createElement('span');s.className='tabtitle';s.textContent=t.t;b.appendChild(s);if(t.aud){var au=document.createElement('span');au.className='aud'+(t.mut?' muted':'');au.setAttribute('role','button');au.setAttribute('aria-label','Toggle tab sound');au.title='Toggle sound';au.innerHTML='<svg class="ic"><use href="#i-vol'+(t.mut?'x':'')+'"/></svg>';au.onclick=function(e){e.stopPropagation();rbIpc('tabmute\t'+t.id);};b.appendChild(au);}var x=document.createElement('span');x.className='tabclose';x.innerHTML='<svg class="ic"><use href="#i-x"/></svg>';x.title='Close tab';x.setAttribute('aria-label','Close tab');x.onclick=function(e){e.stopPropagation();var reduce=window.matchMedia&&matchMedia('(prefers-reduced-motion: reduce)').matches;if(reduce){rbIpc('closetab\t'+t.id);return;}b.classList.add('closing');setTimeout(function(){rbIpc('closetab\t'+t.id);},130);};b.appendChild(x);b.onclick=function(){rbIpc('tab\t'+t.id);};c.appendChild(b);});};
window.rbAddr=function(u){if(document.activeElement!==addr){addr.value=u||'';}};
window.rbStar=function(b){document.getElementById('star').classList.toggle('on',!!b);};
window.rbZoom=function(p){document.getElementById('zoomlabel').textContent=p+'%';};
window.rbFind=function(v){document.getElementById('findbar').hidden=!v;document.body.classList.toggle('find-open',!!v);};
window.rbTheme=function(n){var h=document.documentElement;if(h.dataset.theme===n)return;var reduce=window.matchMedia&&matchMedia('(prefers-reduced-motion: reduce)').matches;if(!reduce)h.classList.add('theming');h.dataset.theme=n;if(!reduce)setTimeout(function(){h.classList.remove('theming');},280);};
window.rbLoading=function(v){document.getElementById('loadbar').classList.toggle('on',!!v);};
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
var st=document.createElement('div');st.className='sstat';var bn=document.createElement('b');bn.textContent=d.page;st.appendChild(bn);st.appendChild(document.createTextNode(' trackers, ads and more blocked on this page'));p.appendChild(st);
var tot=document.createElement('div');tot.className='snote';tot.textContent=d.total+' blocked all time';p.appendChild(tot);
if(!d.on){var off=document.createElement('div');off.className='snote';off.textContent='The blocker is off - turn it on in Settings.';p.appendChild(off);}
var note=document.createElement('div');note.className='snote';note.textContent='If this site seems broken, try Shields down.';p.appendChild(note);
var adv=document.createElement('button');adv.className='sadv';adv.innerHTML='<svg class="ic"><use href="#i-settings"/></svg>';var as=document.createElement('span');as.textContent='Advanced options';adv.appendChild(as);var ch=document.createElement('span');ch.textContent='>';adv.appendChild(ch);adv.onclick=function(){rbIpc('settings');};p.appendChild(adv);
p.hidden=false;};
window.rbShieldsHide=function(){var p=document.getElementById('shieldpanel');if(p)p.hidden=true;};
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
}
