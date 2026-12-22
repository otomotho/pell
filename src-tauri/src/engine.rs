//! The browser engine: tabs are child webviews (WebView2 on Windows).
//!
//! Everything that touches the web engine goes through [`ContentEngine`],
//! so the rest of the app never picks a platform API directly.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Webview, WebviewBuilder, WebviewUrl,
    WindowBuilder,
};

use crate::blocker::Blocker;
#[cfg(windows)]
use crate::com;

#[cfg(windows)]
use windows_core::Interface;

pub type TabId = u32;

/// The area, in logical pixels, the page may draw in.
#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What the chrome knows about a tab.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TabInfo {
    pub id: TabId,
    pub url: String,
    pub title: String,
    /// Whether the page finished loading; `tab-updated` fires on start too.
    pub finished: bool,
    /// The site's icon URL, when it declares one.
    pub favicon: Option<String>,
}

/// One visible page and where it draws.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub struct LayoutEntry {
    pub id: TabId,
    pub rect: Rect,
}

/// The engine's view of a tab, for tests and debugging.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TabLayout {
    pub id: TabId,
    pub rect: Rect,
    pub visible: bool,
    pub suspended: bool,
}

/// A permission a site asked for, waiting for the user's answer.
#[derive(Clone, Debug, serde::Serialize)]
pub struct PermissionRequest {
    pub id: u32,
    pub tab: TabId,
    pub origin: String,
    pub kind: String,
}

/// A permission request held open while the bubble is shown.
#[cfg(windows)]
struct WaitingPermission {
    deferer: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2PermissionRequestedEventArgs,
}

// WebView2 interfaces are apartment-bound, not thread-safe. This one is only
// ever touched from the main thread (see `resolve_permission`); moving it into
// the shared map is what `Send` is for here.
#[cfg(windows)]
unsafe impl Send for WaitingPermission {}

#[cfg(windows)]
type PendingPermissions = std::sync::Arc<Mutex<HashMap<u32, WaitingPermission>>>;

/// A `target=_blank` link or `window.open` call: the chrome opens it as a tab.
#[derive(Clone, Debug, serde::Serialize)]
pub struct NewWindowRequest {
    pub tab: TabId,
    pub url: String,
    /// True when the page asked for a popup (`window.open` with a size).
    pub popup: bool,
    pub width: f64,
    pub height: f64,
}

/// One download, as the chrome lists it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct DownloadInfo {
    pub id: u32,
    pub tab: TabId,
    pub url: String,
    /// Suggested file name, taken from the destination path.
    pub file: String,
    /// Where the file is (or was) written.
    pub path: String,
    /// "started", "finished" or "failed".
    pub state: &'static str,
}

/// Where a tab's find session stands, emitted back to the chrome.
#[derive(Clone, Debug, serde::Serialize)]
pub struct FindResult {
    pub tab: TabId,
    pub count: i32,
    /// 1-based index of the active match, -1 when there is none.
    pub active: i32,
}

/// What the app needs from a web engine. One implementation today
/// ([`TauriEngine`]); the point is that tabs never talk to Tauri directly.
pub trait ContentEngine: Send + Sync {
    fn open(
        &mut self,
        app: &AppHandle,
        input: &str,
        rect: Rect,
        private: bool,
    ) -> Result<TabInfo, String>;
    fn close(&mut self, id: TabId) -> Result<(), String>;
    fn navigate(&mut self, id: TabId, input: &str) -> Result<(), String>;
    fn back(&mut self, id: TabId) -> Result<(), String>;
    fn forward(&mut self, id: TabId) -> Result<(), String>;
    fn reload(&mut self, id: TabId) -> Result<(), String>;
    fn set_bounds(&mut self, id: TabId, rect: Rect) -> Result<(), String>;
    fn activate(&mut self, id: TabId, rect: Rect) -> Result<(), String>;
    fn hide_selector(&mut self, id: TabId, selector: &str) -> Result<(), String>;
    /// Closes a tab's webview and forgets it: the chrome keeps the tab's URL
    /// and reopens it on demand.
    fn discard(&mut self, id: TabId) -> Result<(), String>;
    /// Starts a find session for `query`, or moves to the next/previous match
    /// when the query did not change.
    fn find(
        &mut self,
        app: &AppHandle,
        id: TabId,
        query: &str,
        forward: bool,
    ) -> Result<(), String>;
    fn stop_find(&mut self, id: TabId) -> Result<(), String>;
    fn suspend(&mut self, id: TabId) -> Result<(), String>;
    fn resume(&mut self, id: TabId) -> Result<(), String>;
    /// Shows exactly the pages given (split view), hides the rest.
    fn apply_layout(&mut self, entries: &[LayoutEntry]) -> Result<(), String>;
    fn layout(&self) -> Vec<TabLayout>;
}

struct Tab {
    webview: Webview,
    rect: Rect,
    suspended: bool,
    visible: bool,
    /// The term of the running find session, if any.
    find_term: Option<String>,
}

/// The navigation a toolbar button asks for.
#[derive(Clone, Copy)]
enum HistoryAction {
    Back,
    Forward,
    Reload,
}

/// Selectors hidden per tab, re-applied on every page load.
/// Kept apart from the tab map so page-load callbacks never take its lock.
type Hidden = std::sync::Arc<Mutex<HashMap<TabId, Vec<String>>>>;

/// Find event handler tokens per tab, so a new search can unregister the old ones.
type FindTokens = Arc<Mutex<HashMap<TabId, (i64, i64)>>>;

/// Download bookkeeping shared with the per-tab download handler.
#[derive(Default)]
struct Downloads {
    next_id: AtomicU32,
    by_url: Mutex<HashMap<String, u32>>,
}

pub struct TauriEngine {
    tabs: HashMap<TabId, Tab>,
    hidden: Hidden,
    find_tokens: FindTokens,
    downloads: Arc<Downloads>,
    active: Option<TabId>,
    next_id: TabId,
    extensions: PathBuf,
    /// WebView2 user data folder for private tabs, wiped at startup.
    private_profile: PathBuf,
    blocker: Blocker,
    #[cfg(windows)]
    permissions: PendingPermissions,
    #[cfg(windows)]
    next_permission: Arc<AtomicU32>,
    /// The extension popup, drawn over the page.
    popup: Option<Webview>,
    /// The settings menu, drawn over the page.
    menu: Option<Webview>,
}

impl TauriEngine {
    pub fn new(extensions: PathBuf) -> Self {
        let private_profile = extensions
            .parent()
            .map(|data| data.join("PrivateProfile"))
            .unwrap_or_else(|| PathBuf::from("PrivateProfile"));
        Self {
            tabs: HashMap::new(),
            hidden: Hidden::default(),
            find_tokens: FindTokens::default(),
            downloads: Arc::new(Downloads::default()),
            active: None,
            next_id: 1,
            extensions,
            private_profile,
            blocker: Blocker::default(),
            #[cfg(windows)]
            permissions: PendingPermissions::default(),
            #[cfg(windows)]
            next_permission: Arc::new(AtomicU32::new(1)),
            popup: None,
            menu: None,
        }
    }

    /// Opens a popup window: a plain window with one child webview, because
    /// WebView2 refuses an extension URL as a window's root webview.
    pub fn open_popup(
        &mut self,
        app: &AppHandle,
        url: &str,
        width: f64,
        height: f64,
    ) -> Result<(), String> {
        let parsed = normalize(url)?;
        let label = format!("popup-{}", self.next_id);
        self.next_id += 1;
        let width = width.clamp(240.0, 1200.0);
        let height = height.clamp(240.0, 1000.0);
        let window = WindowBuilder::new(app, &label)
            .title("Pell")
            .inner_size(width, height)
            .build()
            .map_err(|e| e.to_string())?;
        let webview = window
            .add_child(
                WebviewBuilder::new(
                    &label,
                    WebviewUrl::External(
                        tauri::Url::parse("about:blank").expect("about:blank is a valid URL"),
                    ),
                )
                .browser_extensions_enabled(true)
                .extensions_path(&self.extensions),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(width, height),
            )
            .map_err(|e| e.to_string())?;
        if parsed.scheme() == "chrome-extension" {
            navigate_when_ready(webview, parsed);
        } else {
            webview.navigate(parsed).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Shows or hides the extension popup, drawn over the page like Chrome's.
    /// Returns whether it is now open.
    pub fn toggle_extension_popup(
        &mut self,
        app: &AppHandle,
        url: &str,
        rect: Rect,
    ) -> Result<bool, String> {
        if let Some(popup) = self.popup.take() {
            let _ = popup.close();
            return Ok(false);
        }
        let parsed = normalize(url)?;
        let window = app.get_window("main").ok_or("no main window")?;
        let width = 400.0_f64.min(rect.width - 16.0).max(240.0);
        let height = 560.0_f64.min(rect.height - 16.0).max(240.0);
        let position = LogicalPosition::new(rect.x + rect.width - width - 8.0, rect.y + 8.0);
        let label = "ext-popup".to_string();
        let webview = window
            .add_child(
                WebviewBuilder::new(
                    &label,
                    WebviewUrl::External(
                        tauri::Url::parse("about:blank").expect("about:blank is a valid URL"),
                    ),
                )
                .browser_extensions_enabled(true)
                .extensions_path(&self.extensions),
                position,
                LogicalSize::new(width, height),
            )
            .map_err(|e| e.to_string())?;
        if parsed.scheme() == "chrome-extension" {
            navigate_when_ready(webview.clone(), parsed);
        } else {
            webview.navigate(parsed).map_err(|e| e.to_string())?;
        }
        self.popup = Some(webview);
        Ok(true)
    }

    /// Shows or hides the settings menu, drawn over the page (no layout
    /// change). Returns whether it is now open.
    pub fn toggle_menu(&mut self, app: &AppHandle, url: &str, rect: Rect) -> Result<bool, String> {
        if let Some(menu) = self.menu.take() {
            let _ = menu.close();
            return Ok(false);
        }
        let parsed = tauri::Url::parse(url).map_err(|e| e.to_string())?;
        let window = app.get_window("main").ok_or("no main window")?;
        let width = 360.0_f64.min(rect.width - 16.0);
        let height = 620.0_f64.min(rect.height - 16.0);
        let position = LogicalPosition::new(rect.x + rect.width - width - 8.0, rect.y + 8.0);
        let webview = window
            .add_child(
                WebviewBuilder::new("menu", WebviewUrl::External(parsed))
                    // The environment was created with extensions on:
                    // a webview without the same options fails to create.
                    .browser_extensions_enabled(true)
                    .extensions_path(&self.extensions),
                position,
                LogicalSize::new(width, height),
            )
            .map_err(|e| e.to_string())?;
        self.menu = Some(webview);
        Ok(true)
    }

    /// Closes the settings menu if it is open.
    pub fn close_menu(&mut self) {
        if let Some(menu) = self.menu.take() {
            let _ = menu.close();
        }
    }

    /// Answers a pending permission request (the bubble's buttons).
    pub fn resolve_permission(
        &mut self,
        app: &AppHandle,
        id: u32,
        allow: bool,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            let waiting = self
                .permissions
                .lock()
                .map_err(|_| "permissions lock poisoned")?
                .remove(&id)
                .ok_or("no such permission request")?;
            // The WebView2 objects belong to the UI thread.
            app.run_on_main_thread(move || complete_permission(waiting, allow))
                .map_err(|e| e.to_string())
        }
        #[cfg(not(windows))]
        {
            let _ = (app, id, allow);
            Err("permission requests are not supported on this platform".into())
        }
    }

    pub fn blocked(&self) -> u32 {
        self.blocker.blocked()
    }

    /// Whether a tab is playing audio; such a tab is never put to sleep.
    pub fn playing_audio(&self, id: TabId) -> Result<bool, String> {
        let tab = self.tabs.get(&id).ok_or("no such tab")?;
        #[cfg(windows)]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            tab.webview
                .with_webview(move |wv| unsafe {
                    let mut playing = windows_core::BOOL::default();
                    if let Ok(core) = wv.controller().CoreWebView2()
                        && let Ok(core) = core
                            .cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8>()
                        {
                            let _ = core.IsDocumentPlayingAudio(&mut playing);
                        }
                    let _ = tx.send(playing.as_bool());
                })
                .map_err(|e| e.to_string())?;
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|_| "audio state timed out".to_string())
        }
        #[cfg(not(windows))]
        {
            // No audio-state query yet: report "not playing" so the caller
            // keeps its normal sleeping policy.
            let _ = tab;
            Ok(false)
        }
    }

    /// Holds every permission request open and asks the chrome about it.
    #[cfg(windows)]
    fn watch_permissions(&self, webview: &Webview, tab: TabId, app: &AppHandle) {
        let permissions = self.permissions.clone();
        let next = self.next_permission.clone();
        let app = app.clone();
        let _ = webview.with_webview(move |wv| unsafe {
            let controller = wv.controller();
            let Ok(core) = controller.CoreWebView2() else {
                return;
            };
            let handler = webview2_com::PermissionRequestedEventHandler::create(Box::new(
                move |_sender, args: Option<
                    webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2PermissionRequestedEventArgs,
                >| {
                    let Some(args) = args else { return Ok(()) };
                    let origin = com::get(|p| args.Uri(p));
                    let mut kind = webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
                    let _ = args.PermissionKind(&mut kind);
                    let Ok(deferer) = args.GetDeferral() else { return Ok(()) };
                    let id = next.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut map) = permissions.lock() {
                        map.insert(id, WaitingPermission { deferer, args: args.clone() });
                    }
                    // The handler runs on the main thread: emit elsewhere.
                    let app = app.clone();
                    let kind = permission_name(kind).to_string();
                    tauri::async_runtime::spawn(async move {
                        let _ = app.emit("permission-request", PermissionRequest { id, tab, origin, kind });
                    });
                    Ok(())
                },
            ));
            let mut token = 0;
            let _ = core.add_PermissionRequested(&handler, &mut token);
        });
    }

    /// Other platforms have no permission-request hook yet.
    #[cfg(not(windows))]
    fn watch_permissions(&self, _webview: &Webview, _tab: TabId, _app: &AppHandle) {}

    /// Runs a navigation command (back, forward, reload) on a tab.
    fn history(&self, id: TabId, action: HistoryAction) -> Result<(), String> {
        let tab = self.tabs.get(&id).ok_or("no such tab")?;
        #[cfg(windows)]
        {
            tab.webview
                .with_webview(move |wv| unsafe {
                    if let Ok(core) = wv.controller().CoreWebView2() {
                        match action {
                            HistoryAction::Back => {
                                let _ = core.GoBack();
                            }
                            HistoryAction::Forward => {
                                let _ = core.GoForward();
                            }
                            HistoryAction::Reload => {
                                let _ = core.Reload();
                            }
                        }
                    }
                })
                .map_err(|e| e.to_string())
        }
        #[cfg(not(windows))]
        {
            // No WebView2 controller to drive: ask the page itself.
            let script = match action {
                HistoryAction::Back => "history.back()",
                HistoryAction::Forward => "history.forward()",
                HistoryAction::Reload => "location.reload()",
            };
            tab.webview.eval(script).map_err(|e| e.to_string())
        }
    }
}

/// Managed state handed to the commands.
pub struct Tabs(pub Mutex<TauriEngine>);

impl Tabs {
    pub fn new(extensions: PathBuf) -> Self {
        Self(Mutex::new(TauriEngine::new(extensions)))
    }
}

/// Turns what was typed in the address field into a URL:
/// an address stays one, a bare host gets https, anything else is a search.
fn normalize(input: &str) -> Result<tauri::Url, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty address".into());
    }
    if let Ok(url) = tauri::Url::parse(trimmed)
        && matches!(
            url.scheme(),
            "http" | "https" | "about" | "file" | "chrome-extension" | "tauri"
        )
    {
        return Ok(url);
    }
    if !trimmed.contains(char::is_whitespace) && trimmed.contains('.') {
        return tauri::Url::parse(&format!("https://{trimmed}")).map_err(|e| e.to_string());
    }
    let mut url = tauri::Url::parse("https://duckduckgo.com/").map_err(|e| e.to_string())?;
    url.query_pairs_mut().append_pair("q", trimmed);
    Ok(url)
}

/// A stylesheet that hides every selector given, appended to the page.
fn hide_js(selectors: &[String]) -> String {
    let css: String = selectors
        .iter()
        .map(|s| format!("{s} {{ display: none !important; }}\n"))
        .collect();
    let css = serde_json::to_string(&css).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(() => {{
            let s = document.getElementById('__search_hidden');
            if (!s) {{
                s = document.createElement('style');
                s.id = '__search_hidden';
                (document.head || document.documentElement).appendChild(s);
            }}
            s.textContent = {css};
        }})();"
    )
}

fn title_of(url: &tauri::Url) -> String {
    url.host_str().unwrap_or(url.as_str()).to_string()
}

impl ContentEngine for TauriEngine {
    fn open(
        &mut self,
        app: &AppHandle,
        input: &str,
        rect: Rect,
        private: bool,
    ) -> Result<TabInfo, String> {
        let url = normalize(input)?;
        let window = app.get_window("main").ok_or("no main window")?;
        let id = self.next_id;
        self.next_id += 1;
        let label = format!("tab-{id}");

        let hidden = self.hidden.clone();
        // WebView2 refuses a chrome-extension:// URL at webview creation, but
        // accepts it a moment later: start blank, then navigate with retries.
        let extension_page = url.scheme() == "chrome-extension";
        let initial = if extension_page {
            tauri::Url::parse("about:blank").expect("about:blank is a valid URL")
        } else {
            url.clone()
        };
        let new_window_app = app.clone();
        let download_app = app.clone();
        let downloads = self.downloads.clone();
        let builder = WebviewBuilder::new(&label, WebviewUrl::External(initial))
            // The chrome keeps the focus (the address bar after Ctrl+T):
            // clicking in the page gives it back.
            .focused(false)
            // target=_blank and window.open: deny the OS window, let the
            // chrome open a tab instead. Runs on the main thread, so the
            // event is emitted from the async runtime.
            .on_new_window(move |url, features| {
                let app = new_window_app.clone();
                let url = url.to_string();
                let (popup, width, height) = match features.size() {
                    Some(size) => (true, size.width, size.height),
                    None => (false, 0.0, 0.0),
                };
                tauri::async_runtime::spawn(async move {
                    let _ = app.emit(
                        "new-window",
                        NewWindowRequest {
                            tab: id,
                            url,
                            popup,
                            width,
                            height,
                        },
                    );
                });
                NewWindowResponse::Deny
            })
            // Downloads keep WebView2's default destination (the user's
            // Downloads folder) and are reported to the chrome's list.
            .on_download(move |_webview, event| {
                let info = match event {
                    DownloadEvent::Requested { url, destination } => {
                        let url = url.to_string();
                        let download_id = downloads.next_id.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Ok(mut map) = downloads.by_url.lock() {
                            map.insert(url.clone(), download_id);
                        }
                        Some(DownloadInfo {
                            id: download_id,
                            tab: id,
                            url,
                            file: destination
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                            path: destination.display().to_string(),
                            state: "started",
                        })
                    }
                    DownloadEvent::Finished { url, path, success } => {
                        let url = url.to_string();
                        let download_id = downloads
                            .by_url
                            .lock()
                            .ok()
                            .and_then(|mut map| map.remove(&url))
                            .unwrap_or(0);
                        Some(DownloadInfo {
                            id: download_id,
                            tab: id,
                            url,
                            file: path
                                .as_ref()
                                .and_then(|path| path.file_name())
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                            path: path
                                .map(|path| path.display().to_string())
                                .unwrap_or_default(),
                            state: if success { "finished" } else { "failed" },
                        })
                    }
                    _ => None,
                };
                if let Some(info) = info {
                    let app = download_app.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = app.emit("download-updated", info);
                    });
                }
                // true: let the download start.
                true
            })
            .on_page_load(move |webview, payload| {
                // Page-load callbacks run on the main thread, and emitting or
                // evaluating dispatches back to it: doing that here would
                // deadlock. Hand the work to the async runtime instead.
                let app = webview.app_handle().clone();
                let webview = webview.clone();
                let hidden = hidden.clone();
                let url = payload.url().to_string();
                let fallback = title_of(payload.url());
                let finished = payload.event() == PageLoadEvent::Finished;
                tauri::async_runtime::spawn(async move {
                    // The page's own title and icon beat the host name.
                    let title = document_title(&webview, &fallback);
                    let favicon = favicon_uri(&webview);
                    let _ = app.emit(
                        "tab-updated",
                        TabInfo {
                            id,
                            title,
                            url,
                            finished,
                            favicon,
                        },
                    );
                    if finished
                        && let Ok(map) = hidden.lock()
                        && let Some(selectors) = map.get(&id)
                    {
                        let _ = webview.eval(hide_js(selectors));
                    }
                });
            });

        // Extensions only in the normal profile: a private tab gets its own
        // throwaway WebView2 environment instead.
        let builder = if private {
            builder.data_directory(self.private_profile.clone())
        } else {
            builder
                .browser_extensions_enabled(true)
                .extensions_path(&self.extensions)
        };

        let webview = window
            .add_child(
                builder,
                LogicalPosition::new(rect.x, rect.y),
                LogicalSize::new(rect.width.max(1.0), rect.height.max(1.0)),
            )
            .map_err(|e| e.to_string())?;

        self.blocker.install(&webview, id, app.clone())?;
        self.watch_permissions(&webview, id, app);

        if extension_page {
            navigate_when_ready(webview.clone(), url.clone());
        }

        if let Some(previous) = self.active
            && let Some(tab) = self.tabs.get_mut(&previous)
        {
            tab.visible = false;
            let _ = tab.webview.hide();
            let _ = set_memory_level(&tab.webview, true);
        }
        self.active = Some(id);
        self.tabs.insert(
            id,
            Tab {
                webview,
                rect,
                suspended: false,
                visible: true,
                find_term: None,
            },
        );

        Ok(TabInfo {
            id,
            url: url.to_string(),
            title: title_of(&url),
            finished: false,
            favicon: None,
        })
    }

    fn close(&mut self, id: TabId) -> Result<(), String> {
        let tab = self.tabs.remove(&id).ok_or("no such tab")?;
        if self.active == Some(id) {
            self.active = None;
        }
        if let Ok(mut map) = self.hidden.lock() {
            map.remove(&id);
        }
        if let Ok(mut map) = self.find_tokens.lock() {
            map.remove(&id);
        }
        tab.webview.close().map_err(|e| e.to_string())
    }

    fn navigate(&mut self, id: TabId, input: &str) -> Result<(), String> {
        let url = normalize(input)?;
        let webview = &self.tabs.get(&id).ok_or("no such tab")?.webview;
        if url.scheme() == "chrome-extension" {
            navigate_when_ready(webview.clone(), url);
        } else {
            webview.navigate(url).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn back(&mut self, id: TabId) -> Result<(), String> {
        self.history(id, HistoryAction::Back)
    }

    fn forward(&mut self, id: TabId) -> Result<(), String> {
        self.history(id, HistoryAction::Forward)
    }

    fn reload(&mut self, id: TabId) -> Result<(), String> {
        self.history(id, HistoryAction::Reload)
    }

    fn set_bounds(&mut self, id: TabId, rect: Rect) -> Result<(), String> {
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        tab.rect = rect;
        tab.webview
            .set_position(LogicalPosition::new(rect.x, rect.y))
            .map_err(|e| e.to_string())?;
        tab.webview
            .set_size(LogicalSize::new(rect.width.max(1.0), rect.height.max(1.0)))
            .map_err(|e| e.to_string())
    }

    fn apply_layout(&mut self, entries: &[LayoutEntry]) -> Result<(), String> {
        for entry in entries {
            let tab = self.tabs.get_mut(&entry.id).ok_or("no such tab")?;
            tab.rect = entry.rect;
            tab.visible = true;
            tab.webview
                .set_position(LogicalPosition::new(entry.rect.x, entry.rect.y))
                .map_err(|e| e.to_string())?;
            tab.webview
                .set_size(LogicalSize::new(
                    entry.rect.width.max(1.0),
                    entry.rect.height.max(1.0),
                ))
                .map_err(|e| e.to_string())?;
            tab.webview.show().map_err(|e| e.to_string())?;
            set_memory_level(&tab.webview, false)?;
            if tab.suspended {
                resume_webview(&tab.webview)?;
                tab.suspended = false;
            }
        }
        for (id, tab) in &mut self.tabs {
            if !entries.iter().any(|entry| entry.id == *id) {
                tab.visible = false;
                let _ = tab.webview.hide();
                let _ = set_memory_level(&tab.webview, true);
            }
        }
        Ok(())
    }

    fn layout(&self) -> Vec<TabLayout> {
        let mut tabs: Vec<TabLayout> = self
            .tabs
            .iter()
            .map(|(id, tab)| TabLayout {
                id: *id,
                rect: tab.rect,
                visible: tab.visible,
                suspended: tab.suspended,
            })
            .collect();
        tabs.sort_by_key(|tab| tab.id);
        tabs
    }

    fn activate(&mut self, id: TabId, rect: Rect) -> Result<(), String> {
        if let Some(previous) = self.active
            && previous != id
            && let Some(tab) = self.tabs.get_mut(&previous)
        {
            tab.visible = false;
            let _ = tab.webview.hide();
            let _ = set_memory_level(&tab.webview, true);
        }
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        tab.rect = rect;
        tab.visible = true;
        tab.webview
            .set_position(LogicalPosition::new(rect.x, rect.y))
            .map_err(|e| e.to_string())?;
        tab.webview
            .set_size(LogicalSize::new(rect.width.max(1.0), rect.height.max(1.0)))
            .map_err(|e| e.to_string())?;
        tab.webview.show().map_err(|e| e.to_string())?;
        set_memory_level(&tab.webview, false)?;
        if tab.suspended {
            resume_webview(&tab.webview)?;
            tab.suspended = false;
        }
        self.active = Some(id);
        Ok(())
    }

    fn hide_selector(&mut self, id: TabId, selector: &str) -> Result<(), String> {
        let selectors = {
            let mut map = self.hidden.lock().map_err(|_| "hidden lock poisoned")?;
            let list = map.entry(id).or_default();
            if !list.iter().any(|s| s == selector) {
                list.push(selector.to_string());
            }
            list.clone()
        };
        self.tabs
            .get(&id)
            .ok_or("no such tab")?
            .webview
            .eval(hide_js(&selectors))
            .map_err(|e| e.to_string())
    }

    fn discard(&mut self, id: TabId) -> Result<(), String> {
        let tab = self.tabs.remove(&id).ok_or("no such tab")?;
        if self.active == Some(id) {
            self.active = None;
        }
        if let Ok(mut map) = self.hidden.lock() {
            map.remove(&id);
        }
        if let Ok(mut map) = self.find_tokens.lock() {
            map.remove(&id);
        }
        tab.webview.close().map_err(|e| e.to_string())
    }

    fn find(
        &mut self,
        app: &AppHandle,
        id: TabId,
        query: &str,
        forward: bool,
    ) -> Result<(), String> {
        if query.is_empty() {
            return self.stop_find(id);
        }
        let tokens = self.find_tokens.clone();
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        let new_term = tab.find_term.as_deref() != Some(query);
        #[cfg(windows)]
        {
            find_in_webview(&tab.webview, app, id, query, forward, new_term, tokens)?;
            tab.find_term = Some(query.to_string());
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (tab, app, forward, new_term, tokens);
            Err("find is not implemented on this platform yet".into())
        }
    }

    fn stop_find(&mut self, id: TabId) -> Result<(), String> {
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        tab.find_term = None;
        let tokens = self.find_tokens.clone();
        #[cfg(windows)]
        stop_find_in_webview(&tab.webview, id, &tokens)?;
        #[cfg(not(windows))]
        let _ = (tab, tokens);
        Ok(())
    }

    fn suspend(&mut self, id: TabId) -> Result<(), String> {
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        #[cfg(windows)]
        {
            tab.webview
                .with_webview(|wv| {
                    let controller = wv.controller();
                    unsafe {
                        let _ = controller.SetIsVisible(false);
                        if let Ok(core) = controller.CoreWebView2()
                            && let Ok(core) = core.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3>() {
                                let handler = webview2_com::TrySuspendCompletedHandler::create(
                                    Box::new(|_, _| Ok(())),
                                );
                                let _ = core.TrySuspend(&handler);
                            }
                    }
                })
                .map_err(|e| e.to_string())?;
            tab.suspended = true;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = tab;
            Err("suspend is not implemented on this platform yet".into())
        }
    }

    fn resume(&mut self, id: TabId) -> Result<(), String> {
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        tab.webview.show().map_err(|e| e.to_string())?;
        resume_webview(&tab.webview)?;
        tab.suspended = false;
        Ok(())
    }
}

/// Navigates to a `chrome-extension://` page once the webview accepts it.
/// WebView2 rejects such a URL right after creation or a failed load, so this
/// retries every two seconds until the real URL is the target.
fn navigate_when_ready(webview: Webview, target: tauri::Url) {
    tauri::async_runtime::spawn(async move {
        std::thread::sleep(std::time::Duration::from_millis(2000));
        for _ in 0..5 {
            if webview
                .url()
                .map(|current| current == target)
                .unwrap_or(false)
            {
                break;
            }
            let _ = webview.navigate(target.clone());
            std::thread::sleep(std::time::Duration::from_millis(2000));
        }
    });
}

/// Asks WebView2 to trim a tab's memory without losing its page.
/// Used on tabs that are alive but not on screen; `false` restores normal use.
fn set_memory_level(webview: &Webview, low: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
        };
        webview
            .with_webview(move |wv| unsafe {
                if let Ok(core) = wv.controller().CoreWebView2()
                    && let Ok(core) = core.cast::<ICoreWebView2_19>()
                {
                    let _ = core.SetMemoryUsageTargetLevel(if low {
                        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                    } else {
                        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                    });
                }
            })
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    let _ = (webview, low);
    Ok(())
}

/// Completes a held permission request. Must run on the UI thread.
#[cfg(windows)]
fn complete_permission(waiting: WaitingPermission, allow: bool) {
    unsafe {
        let allow_state =
            webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_STATE_ALLOW;
        let deny_state =
            webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_STATE_DENY;
        let _ = waiting
            .args
            .SetState(if allow { allow_state } else { deny_state });
        let _ = waiting.deferer.Complete();
    }
}

/// The document's own title, or `fallback` when it has none.
fn document_title(webview: &Webview, fallback: &str) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = webview.with_webview(move |wv| unsafe {
        let mut title = String::new();
        if let Ok(core) = wv.controller().CoreWebView2() {
            title = com::get(|p| core.DocumentTitle(p));
        }
        let _ = tx.send(title);
    });
    rx.recv_timeout(std::time::Duration::from_secs(2))
        .ok()
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// The page's declared icon URL, if any.
fn favicon_uri(webview: &Webview) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = webview.with_webview(move |wv| unsafe {
        let mut uri = String::new();
        if let Ok(core) = wv.controller().CoreWebView2() {
            if let Ok(core) =
                core.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_15>()
            {
                uri = com::get(|p| core.FaviconUri(p));
            }
        }
        let _ = tx.send(uri);
    });
    rx.recv_timeout(std::time::Duration::from_secs(2))
        .ok()
        .filter(|uri| !uri.is_empty())
}

/// Human name of a WebView2 permission kind.
#[cfg(windows)]
fn permission_name(
    kind: webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_KIND,
) -> &'static str {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ, COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
        COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
    };
    if kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE {
        "microphone"
    } else if kind == COREWEBVIEW2_PERMISSION_KIND_CAMERA {
        "camera"
    } else if kind == COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION {
        "geolocation"
    } else if kind == COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS {
        "notifications"
    } else if kind == COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ {
        "clipboard"
    } else if kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
        "autoplay"
    } else if kind == COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS {
        "sensors"
    } else {
        "other"
    }
}

/// Asks WebView2 to resume a tab suspended with `TrySuspend`.
fn resume_webview(webview: &Webview) -> Result<(), String> {
    #[cfg(windows)]
    webview
        .with_webview(|wv| unsafe {
            let controller = wv.controller();
            let _ = controller.SetIsVisible(true);
            if let Ok(core) = controller.CoreWebView2()
                && let Ok(core) =
                    core.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3>()
            {
                let _ = core.Resume();
            }
        })
        .map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let _ = webview;
    Ok(())
}

/// Starts or advances a find session in a tab through WebView2.
///
/// The old `ICoreWebView2::Find`/`FindNext`/`StopFind` API is no longer in the
/// webview2-com bindings, so this uses the current `ICoreWebView2Find`
/// (`ICoreWebView2_28::Find`): `Start` for a new term, `FindNext`/`FindPrevious`
/// afterwards. Counts come from `MatchCountChanged`/`ActiveMatchIndexChanged`
/// and are emitted as `find-result` (active is 1-based, -1 when none).
#[cfg(windows)]
fn find_in_webview(
    webview: &Webview,
    app: &AppHandle,
    id: TabId,
    query: &str,
    forward: bool,
    new_term: bool,
    tokens: FindTokens,
) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_2, ICoreWebView2_28, ICoreWebView2Environment15,
    };
    use webview2_com::{
        FindActiveMatchIndexChangedEventHandler, FindMatchCountChangedEventHandler,
        FindStartCompletedHandler,
    };
    use windows_core::HSTRING;

    let app = app.clone();
    let query = query.to_string();
    let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let failure_in = failure.clone();

    webview
        .with_webview(move |wv| unsafe {
            let controller = wv.controller();
            let Ok(core) = controller.CoreWebView2() else {
                *failure_in.lock().unwrap() = Some("the page is not ready".into());
                return;
            };
            let Ok(find) = core.cast::<ICoreWebView2_28>().and_then(|core| core.Find()) else {
                *failure_in.lock().unwrap() = Some("this WebView2 runtime has no find API".into());
                return;
            };
            if !new_term {
                let _ = if forward {
                    find.FindNext()
                } else {
                    find.FindPrevious()
                };
                return;
            }
            // A new term: drop the previous session's handlers, start over.
            if let Some((count_token, active_token)) =
                tokens.lock().ok().and_then(|mut map| map.remove(&id))
            {
                let _ = find.remove_MatchCountChanged(count_token);
                let _ = find.remove_ActiveMatchIndexChanged(active_token);
            }
            let Ok(environment) = core
                .cast::<ICoreWebView2_2>()
                .and_then(|core| core.Environment())
            else {
                *failure_in.lock().unwrap() = Some("no WebView2 environment".into());
                return;
            };
            let Ok(environment) = environment.cast::<ICoreWebView2Environment15>() else {
                *failure_in.lock().unwrap() =
                    Some("this WebView2 runtime has no find options".into());
                return;
            };
            let Ok(options) = environment.CreateFindOptions() else {
                *failure_in.lock().unwrap() = Some("could not create find options".into());
                return;
            };
            let _ = options.SetFindTerm(&HSTRING::from(query.as_str()));
            let _ = options.SetShouldHighlightAllMatches(true);
            let _ = options.SetSuppressDefaultFindDialog(true);

            let mut count_token = 0i64;
            let mut active_token = 0i64;
            let app_count = app.clone();
            let _ = find.add_MatchCountChanged(
                &FindMatchCountChangedEventHandler::create(Box::new(move |find, _| {
                    if let Some(find) = find {
                        emit_find(&app_count, id, &find);
                    }
                    Ok(())
                })),
                &mut count_token,
            );
            let app_active = app.clone();
            let _ = find.add_ActiveMatchIndexChanged(
                &FindActiveMatchIndexChangedEventHandler::create(Box::new(move |find, _| {
                    if let Some(find) = find {
                        emit_find(&app_active, id, &find);
                    }
                    Ok(())
                })),
                &mut active_token,
            );
            if let Ok(mut map) = tokens.lock() {
                map.insert(id, (count_token, active_token));
            }

            let find_for_start = find.clone();
            let app_start = app.clone();
            let handler = FindStartCompletedHandler::create(Box::new(move |result| {
                if result.is_ok() {
                    emit_find(&app_start, id, &find_for_start);
                }
                Ok(())
            }));
            if find.Start(&options, &handler).is_err() {
                *failure_in.lock().unwrap() = Some("could not start the find session".into());
            }
        })
        .map_err(|e| e.to_string())?;

    if let Some(message) = failure.lock().ok().and_then(|mut failure| failure.take()) {
        return Err(message);
    }
    Ok(())
}

/// Reads a find session's match count and emits it to the chrome.
#[cfg(windows)]
fn emit_find(
    app: &AppHandle,
    id: TabId,
    find: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Find,
) {
    let mut count = 0;
    let mut active = -1;
    unsafe {
        let _ = find.MatchCount(&mut count);
        let _ = find.ActiveMatchIndex(&mut active);
    }
    let app = app.clone();
    // Event handlers run on the main thread: emit from the async runtime.
    tauri::async_runtime::spawn(async move {
        let _ = app.emit(
            "find-result",
            FindResult {
                tab: id,
                count,
                active,
            },
        );
    });
}

/// Stops a tab's find session and unregisters its event handlers.
#[cfg(windows)]
fn stop_find_in_webview(webview: &Webview, id: TabId, tokens: &FindTokens) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_28;

    let tokens = tokens.clone();
    webview
        .with_webview(move |wv| unsafe {
            let Ok(core) = wv.controller().CoreWebView2() else {
                return;
            };
            let Ok(find) = core.cast::<ICoreWebView2_28>().and_then(|core| core.Find()) else {
                return;
            };
            if let Some((count_token, active_token)) =
                tokens.lock().ok().and_then(|mut map| map.remove(&id))
            {
                let _ = find.remove_MatchCountChanged(count_token);
                let _ = find.remove_ActiveMatchIndexChanged(active_token);
            }
            let _ = find.Stop();
        })
        .map_err(|e| e.to_string())
}
