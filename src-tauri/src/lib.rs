//! Pell: a thin chrome (Svelte) over child webviews.
//!
//! The commands here are the only bridge between the two: the chrome asks
//! for tabs, bounds and page actions; the engine does the rest.

mod blocker;
#[cfg(windows)]
mod com;
mod engine;
mod extensions;
mod memory;
mod storage;

use std::path::PathBuf;

use engine::{ContentEngine, LayoutEntry, Rect, TabInfo, TabLayout, Tabs};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

/// A tab group as saved in the session. Tabs point at it by index.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SessionGroup {
    pub name: String,
    pub color: String,
    pub collapsed: bool,
    /// Made by the automatic grouping: it may be reorganized on restore.
    #[serde(default)]
    pub auto: bool,
}

/// What comes back at launch: the tabs that were open, the one in front and
/// the tab groups. `groups` and `tab_groups` default to empty so sessions
/// written before groups existed still load.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub tabs: Vec<String>,
    pub active: Option<usize>,
    #[serde(default)]
    pub groups: Vec<SessionGroup>,
    /// Group index per tab, `null` for an ungrouped tab, parallel to `tabs`.
    #[serde(default, rename = "tabGroups")]
    pub tab_groups: Vec<Option<usize>>,
}

fn app_data(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}

fn extensions_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app_data(app)?.join("Extensions"))
}

fn session_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app_data(app)?.join("session.json"))
}

#[tauri::command]
async fn load_session(app: AppHandle) -> Result<Option<Session>, String> {
    match std::fs::read_to_string(session_path(&app)?) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(_) => Ok(None),
    }
}

#[tauri::command]
async fn save_session(app: AppHandle, session: Session) -> Result<(), String> {
    let path = session_path(&app)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // Write then rename, so a crash never leaves a truncated session.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_string_pretty(&session).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_tab(
    app: AppHandle,
    tabs: State<'_, Tabs>,
    input: String,
    rect: Rect,
    private: Option<bool>,
) -> Result<TabInfo, String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .open(&app, &input, rect, private.unwrap_or(false))
}

#[tauri::command]
async fn close_tab(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .close(id)
}

#[tauri::command]
async fn navigate_tab(tabs: State<'_, Tabs>, id: u32, input: String) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .navigate(id, &input)
}

#[tauri::command]
async fn back_tab(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .back(id)
}

#[tauri::command]
async fn forward_tab(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .forward(id)
}

#[tauri::command]
async fn reload_tab(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .reload(id)
}

#[tauri::command]
async fn activate_tab(tabs: State<'_, Tabs>, id: u32, rect: Rect) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .activate(id, rect)
}

#[tauri::command]
async fn set_bounds(tabs: State<'_, Tabs>, id: u32, rect: Rect) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .set_bounds(id, rect)
}

#[tauri::command]
async fn apply_layout(tabs: State<'_, Tabs>, entries: Vec<LayoutEntry>) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .apply_layout(&entries)
}

#[tauri::command]
async fn tab_layout(tabs: State<'_, Tabs>) -> Result<Vec<TabLayout>, String> {
    Ok(tabs
        .0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .layout())
}

#[tauri::command]
async fn hide_selector(tabs: State<'_, Tabs>, id: u32, selector: String) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .hide_selector(id, &selector)
}

#[tauri::command]
async fn find_in_page(
    app: AppHandle,
    tabs: State<'_, Tabs>,
    id: u32,
    query: String,
    forward: bool,
) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .find(&app, id, &query, forward)
}

#[tauri::command]
async fn stop_find(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .stop_find(id)
}

#[tauri::command]
async fn suspend_tab(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .suspend(id)
}

#[tauri::command]
async fn resume_tab(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .resume(id)
}

#[tauri::command]
async fn open_popup(
    app: AppHandle,
    tabs: State<'_, Tabs>,
    url: String,
    width: f64,
    height: f64,
) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .open_popup(&app, &url, width, height)
}

#[tauri::command]
async fn discard_tab(tabs: State<'_, Tabs>, id: u32) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .discard(id)
}

#[tauri::command]
async fn tab_playing_audio(tabs: State<'_, Tabs>, id: u32) -> Result<bool, String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .playing_audio(id)
}

#[tauri::command]
async fn toggle_extension_popup(
    app: AppHandle,
    tabs: State<'_, Tabs>,
    url: String,
    rect: Rect,
) -> Result<bool, String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .toggle_extension_popup(&app, &url, rect)
}

#[tauri::command]
async fn toggle_menu(
    app: AppHandle,
    tabs: State<'_, Tabs>,
    url: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<bool, String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .toggle_menu(&app, &url, x, y, width, height)
}

#[tauri::command]
async fn menu_action(
    app: AppHandle,
    tabs: State<'_, Tabs>,
    action: String,
) -> Result<(), String> {
    app.emit_to("main", "menu-action", action)
        .map_err(|e| e.to_string())?;
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .close_menu();
    Ok(())
}

#[tauri::command]
async fn resolve_permission(
    app: AppHandle,
    tabs: State<'_, Tabs>,
    id: u32,
    allow: bool,
) -> Result<(), String> {
    tabs.0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .resolve_permission(&app, id, allow)
}

#[tauri::command]
async fn memory_usage() -> Result<u64, String> {
    memory::private_bytes()
}

/// Removes the private profile's files once no private tab is left.
/// WebView2 releases the files with a delay, so this retries in the background.
#[tauri::command]
async fn wipe_private_profile(app: AppHandle) -> Result<(), String> {
    let dir = app_data(&app)?.join("PrivateProfile");
    tauri::async_runtime::spawn_blocking(move || {
        for _ in 0..20 {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) => std::thread::sleep(std::time::Duration::from_secs(1)),
            }
        }
    });
    Ok(())
}

#[tauri::command]
async fn blocked_count(tabs: State<'_, Tabs>) -> Result<u32, String> {
    Ok(tabs
        .0
        .lock()
        .map_err(|_| "tabs lock poisoned".to_string())?
        .blocked())
}

#[tauri::command]
async fn extension_entries(app: AppHandle) -> Result<Vec<extensions::ExtensionEntry>, String> {
    let root = extensions_dir(&app)?;
    let main = app.get_webview("main").ok_or("no main webview")?;
    let installed = extensions::installed(&main).unwrap_or_default();
    Ok(extensions::folders(&root)
        .into_iter()
        .filter_map(|folder| {
            let folder_name = folder.file_name()?.to_string_lossy().to_string();
            let name = extensions::manifest_name(&folder).unwrap_or_else(|| folder_name.clone());
            let raw = extensions::manifest_raw_name(&folder).unwrap_or_default();
            let id = installed
                .iter()
                .find(|ext| ext.name == name || ext.name == raw)
                .map(|ext| ext.id.clone());
            Some(extensions::ExtensionEntry {
                folder: folder_name,
                path: folder.to_string_lossy().to_string(),
                name,
                id,
                popup: extensions::popup_page(&folder),
            })
        })
        .collect())
}

#[tauri::command]
async fn record_visit(
    store: State<'_, storage::Store>,
    url: String,
    title: String,
) -> Result<(), String> {
    let mut saved = store
        .0
        .lock()
        .map_err(|_| "storage lock poisoned".to_string())?;
    saved.record(&url, &title, storage::now_ms())
}

#[tauri::command]
async fn search_history(
    store: State<'_, storage::Store>,
    query: String,
    limit: usize,
) -> Result<Vec<storage::Entry>, String> {
    let saved = store
        .0
        .lock()
        .map_err(|_| "storage lock poisoned".to_string())?;
    Ok(saved.search(&query, limit))
}

#[tauri::command]
async fn list_history(
    store: State<'_, storage::Store>,
    limit: usize,
) -> Result<Vec<storage::Entry>, String> {
    let saved = store
        .0
        .lock()
        .map_err(|_| "storage lock poisoned".to_string())?;
    Ok(saved.recent(limit))
}

#[tauri::command]
async fn clear_history(store: State<'_, storage::Store>) -> Result<(), String> {
    let mut saved = store
        .0
        .lock()
        .map_err(|_| "storage lock poisoned".to_string())?;
    saved.clear()
}

#[tauri::command]
async fn list_bookmarks(store: State<'_, storage::Store>) -> Result<Vec<storage::Entry>, String> {
    let saved = store
        .0
        .lock()
        .map_err(|_| "storage lock poisoned".to_string())?;
    Ok(saved.bookmarks())
}

#[tauri::command]
async fn toggle_bookmark(
    store: State<'_, storage::Store>,
    url: String,
    title: String,
) -> Result<bool, String> {
    let mut saved = store
        .0
        .lock()
        .map_err(|_| "storage lock poisoned".to_string())?;
    saved.toggle_bookmark(&url, &title, storage::now_ms())
}

#[tauri::command]
async fn is_bookmarked(store: State<'_, storage::Store>, url: String) -> Result<bool, String> {
    let saved = store
        .0
        .lock()
        .map_err(|_| "storage lock poisoned".to_string())?;
    Ok(saved.is_bookmarked(&url))
}

#[tauri::command]
async fn remove_extension(app: AppHandle, folder: String) -> Result<(), String> {
    extensions::remove(&extensions_dir(&app)?, &folder)
}

#[tauri::command]
async fn install_extension(app: AppHandle, input: String) -> Result<String, String> {
    let root = extensions_dir(&app)?;
    // The download and the unzip block, so keep them off the async runtime.
    tauri::async_runtime::spawn_blocking(move || extensions::install(&root, &input))
        .await
        .map_err(|e| e.to_string())?
}

/// Restarts the app so WebView2 loads freshly installed extensions.
#[tauri::command]
async fn restart_app(app: AppHandle) {
    app.restart();
}

/// Copies a directory tree (used once, when the app is renamed).
fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            // One-time move from the old name: keep extensions, session,
            // history and bookmarks (not the old WebView2 profile).
            let data = app_data(app.handle()).map_err(std::io::Error::other)?;
            // A private tab's profile never survives a run.
            let _ = std::fs::remove_dir_all(data.join("PrivateProfile"));
            if !data.exists()
                && let Some(old) = data
                    .parent()
                    .map(|parent| parent.join("app.search.windows"))
                && old.is_dir()
            {
                std::fs::create_dir_all(&data)?;
                for entry in [
                    "Extensions",
                    "session.json",
                    "history.json",
                    "bookmarks.json",
                ] {
                    let from = old.join(entry);
                    let to = data.join(entry);
                    if from.is_dir() {
                        copy_dir(&from, &to)?;
                    } else if from.is_file() {
                        let _ = std::fs::copy(&from, &to);
                    }
                }
            }
            let extensions = extensions_dir(app.handle()).map_err(std::io::Error::other)?;
            std::fs::create_dir_all(&extensions)?;
            app.manage(storage::Store::open(data));
            app.manage(Tabs::new(extensions.clone()));

            WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title("Pell")
                .inner_size(1280.0, 800.0)
                // The chrome owns its shortcuts (Ctrl+F opens our find bar,
                // not WebView2's); content tabs keep the defaults.
                .browser_accelerator_keys(false)
                .browser_extensions_enabled(true)
                .extensions_path(&extensions)
                .build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_session,
            save_session,
            open_tab,
            close_tab,
            navigate_tab,
            back_tab,
            forward_tab,
            reload_tab,
            activate_tab,
            set_bounds,
            apply_layout,
            tab_layout,
            hide_selector,
            find_in_page,
            stop_find,
            suspend_tab,
            resume_tab,
            blocked_count,
            discard_tab,
            open_popup,
            tab_playing_audio,
            toggle_extension_popup,
            toggle_menu,
            menu_action,
            resolve_permission,
            memory_usage,
            wipe_private_profile,
            extension_entries,
            record_visit,
            search_history,
            list_history,
            clear_history,
            list_bookmarks,
            toggle_bookmark,
            is_bookmarked,
            install_extension,
            remove_extension,
            restart_app
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
