//! Network-level ad and tracker blocking for a content webview.
//!
//! WebView2 raises every request before it leaves the process; a blocked
//! host is answered with a 403 and an empty body, so nothing downloads,
//! nothing runs and nothing is cached.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

#[cfg(windows)]
use tauri::Emitter;
use tauri::{AppHandle, Webview};
#[cfg(windows)]
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, ICoreWebView2_2,
    ICoreWebView2WebResourceRequestedEventArgs,
};
#[cfg(windows)]
use webview2_com::WebResourceRequestedEventHandler;
#[cfg(windows)]
use windows_core::{HSTRING, Interface};

#[cfg(windows)]
use crate::com;

/// Hosts (and their subdomains) blocked before a request is made.
const BLOCKLIST: &str = include_str!("../resources/blocklist.txt");

#[derive(Clone)]
pub struct Blocker {
    hosts: Arc<Vec<String>>,
    blocked: Arc<AtomicU32>,
}

impl Default for Blocker {
    fn default() -> Self {
        Self {
            hosts: Arc::new(
                BLOCKLIST
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(str::to_ascii_lowercase)
                    .collect(),
            ),
            blocked: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl Blocker {
    pub fn blocked(&self) -> u32 {
        self.blocked.load(Ordering::Relaxed)
    }

    #[cfg(windows)]
    fn blocks(&self, uri: &str) -> bool {
        let Some(host) = tauri::Url::parse(uri)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        else {
            return false;
        };
        self.hosts
            .iter()
            .any(|blocked| host == *blocked || host.ends_with(&format!(".{blocked}")))
    }

    /// Filters every request of `webview`; blocked hosts never reach the network.
    #[cfg(windows)]
    pub fn install(&self, webview: &Webview, tab_id: u32, app: AppHandle) -> Result<(), String> {
        let blocker = self.clone();
        webview
            .with_webview(move |wv| unsafe {
                let controller = wv.controller();
                let Ok(core) = controller.CoreWebView2() else {
                    return;
                };
                let Ok(env) = core
                    .cast::<ICoreWebView2_2>()
                    .and_then(|core| core.Environment())
                else {
                    return;
                };
                let _ = core.AddWebResourceRequestedFilter(
                    &HSTRING::from("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                );
                let handler = WebResourceRequestedEventHandler::create(Box::new(
                    move |_sender, args: Option<ICoreWebView2WebResourceRequestedEventArgs>| {
                        let Some(args) = args else { return Ok(()) };
                        let uri = com::get(|p| args.Request()?.Uri(p));
                        if blocker.blocks(&uri) {
                            blocker.blocked.fetch_add(1, Ordering::Relaxed);
                            if let Ok(response) = env.CreateWebResourceResponse(
                                None,
                                403,
                                &HSTRING::from("Blocked"),
                                None,
                            ) {
                                let _ = args.SetResponse(&response);
                            }
                            // The handler runs on the main thread; emitting
                            // from it directly would deadlock.
                            let app = app.clone();
                            tauri::async_runtime::spawn(async move {
                                let _ = app.emit("ad-blocked", tab_id);
                            });
                        }
                        Ok(())
                    },
                ));
                let mut token = 0;
                let _ = core.add_WebResourceRequested(&handler, &mut token);
            })
            .map_err(|e| e.to_string())
    }

    /// Other platforms have no WebView2 request hook yet: nothing is blocked.
    #[cfg(not(windows))]
    pub fn install(&self, _webview: &Webview, _tab_id: u32, _app: AppHandle) -> Result<(), String> {
        Ok(())
    }
}
