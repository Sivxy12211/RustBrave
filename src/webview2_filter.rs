//! Native WebView2 request interception (`WebResourceRequested`).
//!
//! The loopback proxy sees HTTPS only as `CONNECT host:port` tunnels:
//! no path, no resource type, no initiating page. WebView2 itself
//! terminates TLS for its own requests, so this event is the earliest
//! reliable point where the full URL (scheme, host, path, query),
//! the resource context (script/image/fetch/...), and — via the
//! per-tab registration — the initiating tab are all known.
//!
//! Registration model (per Microsoft's source-kind guidance):
//! - every tab webview registers for `DOCUMENT` source-kind requests,
//!   attributed to that tab with the tab's current URL as origin;
//! - the chrome webview additionally registers for ALL source kinds
//!   exactly once per profile and acts only on non-DOCUMENT kinds
//!   (service/shared workers, whose events are raised profile-wide
//!   and must be handled by only one webview to avoid duplicates).
//!
//! A blocked request gets a synthesized empty 403 response here and
//! never reaches the proxy, so each blocked request is recorded
//! exactly once (by whichever layer blocks it). Once the profile-wide
//! handler is installed, `proxy::set_native_active` turns the proxy
//! into a pure transport: it must not re-decide a host-only CONNECT
//! against full-URL path rules the native layer already applied.
//!
//! Safety: COM calls are the `unsafe` sys bindings from
//! webview2-com. They are confined to registration, event reading,
//! and response creation in this module; all decisions are pure Rust
//! (`core::decide_blocked`) over owned Strings copied out of COM
//! pointers (`take_pwstr` copies and frees). Handler closures capture
//! only `Arc` state (engine, block state, tab URL cell) — never
//! `App` — so no borrow of GUI state crosses into the callback.

use std::sync::{Arc, Mutex};

use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::core::{HSTRING, Interface, PWSTR};
use wry::{WebView, WebViewExtWindows};

use crate::core;
use crate::proxy::{BlockScope, SharedBlock, record_block, set_native_active};

/// Register the filtering handler on a webview. Returns the event
/// registration token for later removal (tab close), or `None` when
/// registration failed (filtering falls back to the proxy alone).
pub fn register(
    view: &WebView,
    engine: core::SharedEngine,
    block: SharedBlock,
    tab_id: Option<u64>,
    url_cell: Option<Arc<Mutex<String>>>,
    all_kinds: bool,
) -> Option<i64> {
    let webview = view.webview();
    let env = view.environment();
    let filter = HSTRING::from("*");
    // SAFETY: `webview`/`env` are live COM interfaces owned by wry
    // for this webview; the filter registration is a plain COM call.
    unsafe {
        match webview.cast::<ICoreWebView2_22>() {
            Ok(wv22) => {
                let kinds = if all_kinds {
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL
                } else {
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT
                };
                let _ = wv22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &filter,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    kinds,
                );
            }
            Err(_) => {
                let _ = webview
                    .AddWebResourceRequestedFilter(&filter, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
            }
        }
    }
    let native_flag = Arc::clone(&block);
    let handler = WebResourceRequestedEventHandler::create(Box::new(
        move |_, args| -> windows::core::Result<()> {
            let Some(args) = args else {
                return Ok(());
            };
            handle(
                &env,
                &args,
                &engine,
                &block,
                tab_id,
                url_cell.as_ref(),
                all_kinds,
            )
        },
    ));
    let mut token: i64 = 0;
    // SAFETY: registering the handler; WebView2 AddRefs it for the
    // registration's lifetime, and `token` receives the removal token.
    let registered = unsafe { webview.add_WebResourceRequested(&handler, &mut token) };
    match registered {
        Ok(()) => {
            if all_kinds {
                // The profile-wide handler sees every subresource and
                // worker request with the full URL, so the proxy must
                // stop making host-only decisions from here on.
                set_native_active(&native_flag);
            }
            Some(token)
        }
        Err(_) => None,
    }
}

/// Remove a previously registered handler (tab close). Best-effort.
pub fn unregister(view: &WebView, token: i64) {
    // SAFETY: token came from `register` on this same webview.
    unsafe {
        let _ = view.webview().remove_WebResourceRequested(token);
    }
}

fn context_type(ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
        "document"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET {
        "stylesheet"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE {
        "image"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA {
        "media"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT {
        "font"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
        "script"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        || ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
    {
        "xmlhttprequest"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET {
        "websocket"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING {
        "ping"
    } else {
        "other"
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(
    env: &ICoreWebView2Environment,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    engine: &core::SharedEngine,
    block: &SharedBlock,
    tab_id: Option<u64>,
    url_cell: Option<&Arc<Mutex<String>>>,
    all_kinds: bool,
) -> windows::core::Result<()> {
    // SAFETY: `args` is the live event-args COM object for this
    // request; all calls below are standard getters/setter on it.
    unsafe {
        if all_kinds {
            // Profile-wide registration: document-sourced requests
            // are owned by the per-tab handlers; acting here too
            // would double-count them.
            if let Ok(args2) = args.cast::<ICoreWebView2WebResourceRequestedEventArgs2>() {
                let mut kind = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_NONE;
                args2.RequestedSourceKind(&mut kind)?;
                if kind == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT {
                    return Ok(());
                }
            }
        }
        let request = args.Request()?;
        let mut uri_pw = PWSTR::null();
        request.Uri(&mut uri_pw)?;
        // Copies the string and frees the COM allocation.
        let uri = take_pwstr(uri_pw);
        if !(uri.starts_with("https://") || uri.starts_with("http://")) {
            return Ok(());
        }
        let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
        args.ResourceContext(&mut ctx)?;
        let resource_type = context_type(ctx);
        // Attribution: subresources use the tab's current URL (set
        // from the navigation handler before the page loads). For
        // document requests the destination itself is the origin —
        // the same rule the navigation handler applies
        // (`Some(&url)`) — because the cell still holds the *previous*
        // page at navigation time, and judging a main-frame document
        // as a third-party subresource of the old page wrongly fires
        // `$third-party` host rules (e.g. EasyPrivacy's
        // `||127.0.0.1^$third-party,...`) and refuses the navigation.
        let cell_origin = url_cell
            .map(|cell| cell.lock().unwrap_or_else(|p| p.into_inner()).clone())
            .filter(|s| !s.is_empty());
        let origin = if resource_type == "document" {
            Some(uri.clone())
        } else {
            cell_origin
        };
        let (enabled, shields_off) = {
            let state = block.lock().unwrap_or_else(|p| p.into_inner());
            (state.enabled, state.shields_off.clone())
        };
        let decision = {
            let eng = core::lock_engine(engine);
            core::decide_blocked(
                &uri,
                &eng,
                enabled,
                &shields_off,
                origin.as_deref(),
                resource_type,
            )
        };
        if let Ok(Some(source)) = decision {
            let status = HSTRING::from("Forbidden");
            let headers = HSTRING::from("Content-Length: 0\r\n");
            let response = env.CreateWebResourceResponse(None, 403, &status, &headers)?;
            args.SetResponse(&response)?;
            let origin_host = origin
                .as_deref()
                .map(crate::favicon::keyed_host)
                .unwrap_or_default();
            // Per-tab handlers know the tab; the profile-wide handler
            // deliberately does not, so its events stay Profile-scoped
            // and are never charged to whichever tab happens to be
            // active.
            let scope = if tab_id.is_some() {
                BlockScope::Tab
            } else {
                BlockScope::Profile
            };
            record_block(
                block,
                tab_id,
                scope,
                &origin_host,
                &crate::favicon::keyed_host(&uri),
                resource_type,
                source.label(),
                "webview2",
                "network",
            );
        }
        Ok(())
    }
}
