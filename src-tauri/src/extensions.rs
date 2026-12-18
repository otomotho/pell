//! Browser extensions: WebView2 loads every unpacked extension found in
//! the Extensions folder (wry iterates its subfolders at startup), and the
//! profile tells us the id each one got, which the popup needs.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use tauri::Webview;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_13, ICoreWebView2BrowserExtensionList, ICoreWebView2Profile7,
};
use webview2_com::ProfileGetBrowserExtensionsCompletedHandler;
use windows_core::Interface;

use crate::com;

#[derive(Clone, Debug, serde::Serialize)]
pub struct InstalledExtension {
    pub id: String,
    pub name: String,
}

/// One extension folder, matched to the id WebView2 gave it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ExtensionEntry {
    pub folder: String,
    pub name: String,
    pub id: Option<String>,
    pub popup: Option<String>,
}

/// Lists the extensions WebView2 loaded for this profile.
pub fn installed(webview: &Webview) -> Result<Vec<InstalledExtension>, String> {
    let (tx, rx) = mpsc::channel();
    webview
        .with_webview(move |wv| unsafe {
            let controller = wv.controller();
            let Ok(core) = controller.CoreWebView2() else {
                return;
            };
            let Ok(profile) = core
                .cast::<ICoreWebView2_13>()
                .and_then(|core| core.Profile())
                .and_then(|profile| profile.cast::<ICoreWebView2Profile7>())
            else {
                return;
            };
            let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(
                move |hr, list: Option<ICoreWebView2BrowserExtensionList>| {
                    let mut found = Vec::new();
                    if hr.is_ok() {
                        if let Some(list) = list {
                            let mut count = 0;
                            if list.Count(&mut count).is_ok() {
                                for index in 0..count {
                                    if let Ok(extension) = list.GetValueAtIndex(index) {
                                        found.push(InstalledExtension {
                                            id: com::get(|p| extension.Id(p)),
                                            name: com::get(|p| extension.Name(p)),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    let _ = tx.send(found);
                    Ok(())
                },
            ));
            let _ = profile.GetBrowserExtensions(&handler);
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| "listing extensions timed out".to_string())
}

/// The popup page an extension declares in its manifest.
pub fn popup_page(folder: &Path) -> Option<String> {
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("manifest.json")).ok()?).ok()?;
    manifest
        .pointer("/action/default_popup")
        .or_else(|| manifest.pointer("/browser_action/default_popup"))
        .and_then(|page| page.as_str())
        .map(str::to_string)
}

/// The extension's display name, as WebView2 knows it.
pub fn manifest_name(folder: &Path) -> Option<String> {
    let raw = manifest_raw_name(folder)?;
    // Chrome extensions may localize their name: "__MSG_extName__".
    if let Some(key) = raw
        .strip_prefix("__MSG_")
        .and_then(|rest| rest.strip_suffix("__"))
    {
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(folder.join("manifest.json")).ok()?).ok()?;
        let locale = manifest
            .get("default_locale")
            .and_then(|locale| locale.as_str())
            .unwrap_or("en");
        let messages: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(folder.join("_locales").join(locale).join("messages.json"))
                .ok()?,
        )
        .ok()?;
        return messages
            .get(key)
            .and_then(|message| message.get("message"))
            .and_then(|message| message.as_str())
            .map(str::to_string);
    }
    Some(raw)
}

/// The name exactly as the manifest spells it, localization placeholders included.
pub fn manifest_raw_name(folder: &Path) -> Option<String> {
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("manifest.json")).ok()?).ok()?;
    manifest
        .get("name")
        .and_then(|name| name.as_str())
        .map(str::to_string)
}

/// Every unpacked extension folder under `root`.
pub fn folders(root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.join("manifest.json").is_file())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}
