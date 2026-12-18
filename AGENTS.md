# search-windows

Search for Windows: a thin browser chrome written in Svelte, over child
WebView2 tabs managed in Rust by Tauri.

## Stack

- Tauri 2 (Rust) + SvelteKit 2 / Svelte 5 + TypeScript
- WebView2 (Chromium, Evergreen runtime already on Windows 10/11)
- pnpm (Bun is not installed on this machine; npm is never used)

## Commands

```sh
pnpm install          # dependencies
pnpm tauri dev        # run the app (needs the dev server through beforeDevCommand)
pnpm tauri build      # installer
pnpm check            # svelte-check + tsc
pnpm test:smoke       # CDP end-to-end test, see below
```

## Architecture

- `src/` - the chrome UI (tab strip, address bar, hide-selector field, ad counter, extensions panel).
- `src-tauri/src/engine.rs` - `ContentEngine` trait + `TauriEngine`:
  one Tauri child webview per tab, positioned inside the content area.
- `src-tauri/src/blocker.rs` - network-level ad/tracker filter:
  `WebResourceRequested` answers blocklisted hosts with a 403 before they leave.
  The host list is `src-tauri/resources/blocklist.txt`.
- `src-tauri/src/extensions.rs` - extensions are unpacked Chrome extensions under
  `%APPDATA%\app.search.windows\Extensions\<name>`; wry loads every subfolder at startup
  (WebView2 `AddBrowserExtension`), and the profile gives each one its real id.
- `src-tauri/src/com.rs` - helpers for WebView2 COM string out-parameters.
- `src-tauri/src/lib.rs` - commands bridging the chrome and the engine
  (`open_tab`, `close_tab`, `navigate_tab`, `back_tab`, `forward_tab`,
  `reload_tab`, `activate_tab`, `set_bounds`, `apply_layout`, `tab_layout`,
  `hide_selector`, `find_in_page`, `stop_find`, `suspend_tab`, `resume_tab`,
  `blocked_count`, `extension_entries`, `load_session`, `save_session`).
- The chrome decides what is visible: one page, or up to four side by side in
  split view (draggable dividers), sent to the engine as a layout
  (`apply_layout`). Tabs show at the top or in a side panel; both use the
  same list.
- Sessions are saved to `%APPDATA%\app.search.windows\session.json` (atomic write),
  and restored lazily: only the active tab loads, the others wait for a click.
- `static/fixture.html` - a page the smoke test loads, no network needed.

## Invariants

- The chrome never touches a web engine directly; everything goes through
  `ContentEngine`.
- Multi-webview uses Tauri's `unstable` feature. Keep that usage confined
  to `engine.rs` so an API change is one file.
- Never embed a second Chromium: the content runs on the system WebView2.
- Page-load callbacks run on the main thread: never call `emit`/`eval`/`navigate`
  from them directly, defer to `tauri::async_runtime::spawn`.

## Chrome shortcuts, find, downloads

- Shortcuts are handled by the chrome UI (keydown in `src/routes/+page.svelte`):
  Ctrl+T new tab, Ctrl+W close, Ctrl+L address field, Ctrl+F find bar,
  Ctrl+Tab / Ctrl+Shift+Tab cycle, Ctrl+Shift+T reopen the last closed tab
  (a 10-entry stack of URLs), Ctrl+1..9 jump to tab N.
  **They only work while the chrome has focus.** A click inside a page focuses
  its child webview, and keys then go to the page, not the chrome; click the
  tab strip or address bar to get them back. The chrome webview is built with
  `browser_accelerator_keys(false)` so WebView2's own Ctrl+F does not compete;
  content tabs keep the default browser shortcuts.
- New windows (`target=_blank`, `window.open`) are denied at the engine
  (`WebviewBuilder::on_new_window` returns `Deny`) and re-opened by the chrome
  as a tab through the `new-window` event. The opener relationship is lost, so
  popups that write into the opened window (OAuth popups) do not work.
- Find uses WebView2's current `ICoreWebView2Find` API (`ICoreWebView2_28::Find`,
  reached through `with_webview` in `engine.rs`); the old
  `Find`/`FindNext`/`StopFind` is no longer in the webview2-com bindings. The
  match count and 1-based active index come from `MatchCountChanged` /
  `ActiveMatchIndexChanged` and are emitted as `find-result`. This needs
  WebView2 runtime 1.0.3405+; older runtimes get an error back.
- Downloads are wired through `WebviewBuilder::on_download` (`download-updated`
  events). wry marks the download as handled with WebView2's default
  destination, so files save silently to the user's Downloads folder (no save
  dialog) and the chrome's Downloads panel is an in-memory list only.

## Bitwarden (and other Chrome extensions)

Download the official Chrome build and unpack it in the Extensions folder,
then restart the app:

```powershell
$zip = Join-Path $env:TEMP "bitwarden-chrome.zip"
Invoke-WebRequest "https://github.com/bitwarden/clients/releases/download/browser-v2026.11.2/bit-dist-chrome-2026.11.2.zip" -OutFile $zip
$dest = Join-Path $env:APPDATA "app.search.windows\Extensions\bitwarden"
New-Item -ItemType Directory -Force $dest | Out-Null
Expand-Archive $zip -DestinationPath $dest -Force
```

The extension list in the app shows the loaded name and id; Popup opens the
extension's `action.default_popup` as a tab. Known limits: extension updates are
manual, there is no Chrome Web Store install flow, and Bitwarden's native
messaging to the desktop app is not wired.

## Smoke tests

```powershell
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=9222"
pnpm tauri dev
pnpm test:smoke     # tabs, navigation, ad blocker, hide, sleep, extension popup, session
node tests/bitwarden.mjs   # the real Bitwarden popup (needs it installed)
```

The test connects over CDP to the running app, drives the real chrome UI,
and asserts on the content pages. `tests/install-fixtures.ps1` copies the
fixture extension into place; restart the app after installing one.

## Playbook

Rules and conventions come from `D:\1-Projets\context-engineering`
(see its `AGENTS.md`).
