//! The browser engine: tabs are child webviews (WebView2 on Windows).
//!
//! Everything that touches the web engine goes through [`ContentEngine`],
//! so the rest of the app never picks a platform API directly.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use tauri::webview::PageLoadEvent;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Webview, WebviewBuilder, WebviewUrl,
};

use crate::blocker::Blocker;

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

/// What the app needs from a web engine. One implementation today
/// ([`TauriEngine`]); the point is that tabs never talk to Tauri directly.
pub trait ContentEngine: Send + Sync {
    fn open(&mut self, app: &AppHandle, input: &str, rect: Rect) -> Result<TabInfo, String>;
    fn close(&mut self, id: TabId) -> Result<(), String>;
    fn navigate(&mut self, id: TabId, input: &str) -> Result<(), String>;
    fn back(&mut self, id: TabId) -> Result<(), String>;
    fn forward(&mut self, id: TabId) -> Result<(), String>;
    fn reload(&mut self, id: TabId) -> Result<(), String>;
    fn set_bounds(&mut self, id: TabId, rect: Rect) -> Result<(), String>;
    fn activate(&mut self, id: TabId, rect: Rect) -> Result<(), String>;
    fn hide_selector(&mut self, id: TabId, selector: &str) -> Result<(), String>;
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

pub struct TauriEngine {
    tabs: HashMap<TabId, Tab>,
    hidden: Hidden,
    active: Option<TabId>,
    next_id: TabId,
    extensions: PathBuf,
    blocker: Blocker,
}

impl TauriEngine {
    pub fn new(extensions: PathBuf) -> Self {
        Self {
            tabs: HashMap::new(),
            hidden: Hidden::default(),
            active: None,
            next_id: 1,
            extensions,
            blocker: Blocker::default(),
        }
    }

    pub fn blocked(&self) -> u32 {
        self.blocker.blocked()
    }

    /// Runs a navigation command (back, forward, reload) on a tab.
    fn history(&self, id: TabId, action: HistoryAction) -> Result<(), String> {
        let tab = self.tabs.get(&id).ok_or("no such tab")?;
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
    if let Ok(url) = tauri::Url::parse(trimmed) {
        if matches!(url.scheme(), "http" | "https" | "about" | "file" | "chrome-extension") {
            return Ok(url);
        }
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
    fn open(&mut self, app: &AppHandle, input: &str, rect: Rect) -> Result<TabInfo, String> {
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
        let builder = WebviewBuilder::new(&label, WebviewUrl::External(initial))
            .browser_extensions_enabled(true)
            .extensions_path(&self.extensions)
            .on_page_load(move |webview, payload| {
                // Page-load callbacks run on the main thread, and emitting or
                // evaluating dispatches back to it: doing that here would
                // deadlock. Hand the work to the async runtime instead.
                let app = webview.app_handle().clone();
                let webview = webview.clone();
                let hidden = hidden.clone();
                let url = payload.url().to_string();
                let title = title_of(payload.url());
                let finished = payload.event() == PageLoadEvent::Finished;
                tauri::async_runtime::spawn(async move {
                    let _ = app.emit(
                        "tab-updated",
                        TabInfo {
                            id,
                            title,
                            url,
                            finished,
                        },
                    );
                    if finished {
                        if let Ok(map) = hidden.lock() {
                            if let Some(selectors) = map.get(&id) {
                                let _ = webview.eval(hide_js(selectors));
                            }
                        }
                    }
                });
            });

        let webview = window
            .add_child(
                builder,
                LogicalPosition::new(rect.x, rect.y),
                LogicalSize::new(rect.width.max(1.0), rect.height.max(1.0)),
            )
            .map_err(|e| e.to_string())?;

        self.blocker.install(&webview, id, app.clone())?;

        if extension_page {
            navigate_when_ready(webview.clone(), url.clone());
        }

        if let Some(previous) = self.active {
            if let Some(tab) = self.tabs.get_mut(&previous) {
                tab.visible = false;
                let _ = tab.webview.hide();
            }
        }
        self.active = Some(id);
        self.tabs.insert(
            id,
            Tab {
                webview,
                rect,
                suspended: false,
                visible: true,
            },
        );

        Ok(TabInfo {
            id,
            url: url.to_string(),
            title: title_of(&url),
            finished: false,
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
            if tab.suspended {
                resume_webview(&tab.webview)?;
                tab.suspended = false;
            }
        }
        for (id, tab) in &mut self.tabs {
            if !entries.iter().any(|entry| entry.id == *id) {
                tab.visible = false;
                let _ = tab.webview.hide();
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
        if let Some(previous) = self.active {
            if previous != id {
                if let Some(tab) = self.tabs.get_mut(&previous) {
                    tab.visible = false;
                    let _ = tab.webview.hide();
                }
            }
        }
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        tab.rect = rect;
        tab.visible = true;
        tab.webview.set_position(LogicalPosition::new(rect.x, rect.y)).map_err(|e| e.to_string())?;
        tab.webview
            .set_size(LogicalSize::new(rect.width.max(1.0), rect.height.max(1.0)))
            .map_err(|e| e.to_string())?;
        tab.webview.show().map_err(|e| e.to_string())?;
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

    fn suspend(&mut self, id: TabId) -> Result<(), String> {
        let tab = self.tabs.get_mut(&id).ok_or("no such tab")?;
        #[cfg(windows)]
        {
            tab.webview
                .with_webview(|wv| {
                    let controller = wv.controller();
                    unsafe {
                        let _ = controller.SetIsVisible(false);
                        if let Ok(core) = controller.CoreWebView2() {
                            if let Ok(core) = core.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3>() {
                                let handler = webview2_com::TrySuspendCompletedHandler::create(
                                    Box::new(|_, _| Ok(())),
                                );
                                let _ = core.TrySuspend(&handler);
                            }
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

/// Asks WebView2 to resume a tab suspended with `TrySuspend`.
fn resume_webview(webview: &Webview) -> Result<(), String> {
    #[cfg(windows)]
    webview
        .with_webview(|wv| unsafe {
            let controller = wv.controller();
            let _ = controller.SetIsVisible(true);
            if let Ok(core) = controller.CoreWebView2() {
                if let Ok(core) = core.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3>() {
                    let _ = core.Resume();
                }
            }
        })
        .map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let _ = webview;
    Ok(())
}
