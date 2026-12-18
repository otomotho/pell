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
  Installing from the Chrome Web Store downloads the CRX over WinHTTP, checks the
  `Cr24` magic, that the header's `crx_id` and public key belong to the requested id,
  then unpacks the zip into `Extensions\<id>`. The CRX signatures are **not**
  verified: the header check catches the wrong extension, not a tampered payload.
- `src-tauri/src/com.rs` - helpers for WebView2 COM string out-parameters.
- `src-tauri/src/lib.rs` - commands bridging the chrome and the engine
  (`open_tab`, `close_tab`, `navigate_tab`, `back_tab`, `forward_tab`,
  `reload_tab`, `activate_tab`, `set_bounds`, `apply_layout`, `tab_layout`,
  `hide_selector`, `suspend_tab`, `resume_tab`, `blocked_count`,
  `extension_entries`, `install_extension`, `remove_extension`, `restart_app`,
  `load_session`, `save_session`).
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

## Bitwarden (and other Chrome extensions)

In the Extensions panel, paste a Chrome Web Store URL
(`https://chromewebstore.google.com/detail/<slug>/<id>`) or the 32-letter id
(Bitwarden: `nngceckbapebfimnlniiiahkandclblb`) and press Install, then Restart.
The CRX comes from Google's official update endpoint. The header is checked
against the id but the CRX signature is not verified, so only install
extensions you trust from ids you trust.

Each row also has Folder (reveals it in Explorer) and Remove (deletes the
folder after a confirm). The popup opens `action.default_popup` as a tab.
Known limits: extension updates are manual (reinstall the same id: the folder
is replaced), Bitwarden's native messaging to the desktop app is not wired, and
an installed extension stays unloaded until the app restarts.

The manual route still works - download the official Chrome build and unpack it
in the Extensions folder:

```powershell
$zip = Join-Path $env:TEMP "bitwarden-chrome.zip"
Invoke-WebRequest "https://github.com/bitwarden/clients/releases/download/browser-v2026.11.2/bit-dist-chrome-2026.11.2.zip" -OutFile $zip
$dest = Join-Path $env:APPDATA "app.search.windows\Extensions\bitwarden"
New-Item -ItemType Directory -Force $dest | Out-Null
Expand-Archive $zip -DestinationPath $dest -Force
```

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
