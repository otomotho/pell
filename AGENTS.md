# pell

Pell: a thin browser chrome written in Svelte, over child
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
  `%APPDATA%\app.pell.browser\Extensions\<name>`; wry loads every subfolder at startup
  (WebView2 `AddBrowserExtension`), and the profile gives each one its real id.
  Installing from the Chrome Web Store downloads the CRX over WinHTTP, checks the
  `Cr24` magic, that the header's `crx_id` and public key belong to the requested id,
  then unpacks the zip into `Extensions\<id>`. The CRX signatures are **not**
  verified: the header check catches the wrong extension, not a tampered payload.
- `src-tauri/src/com.rs` - helpers for WebView2 COM string out-parameters.
- `src-tauri/src/storage.rs` - history and bookmarks, kept in memory and
  saved as JSON. History is capped at 5000 entries (newest first), a repeat
  visit of the same URL within 3 seconds is merged, and both files are written
  atomically. Unit tests: `cargo test`.
- `src-tauri/src/lib.rs` - commands bridging the chrome and the engine
  (`open_tab`, `close_tab`, `navigate_tab`, `back_tab`, `forward_tab`,
  `reload_tab`, `activate_tab`, `set_bounds`, `apply_layout`, `tab_layout`,
  `hide_selector`, `find_in_page`, `stop_find`, `suspend_tab`, `resume_tab`,
  `blocked_count`, `extension_entries`, `install_extension`, `remove_extension`,
  `restart_app`, `load_session`, `save_session`, `record_visit`,
  `search_history`, `list_history`, `clear_history`, `list_bookmarks`,
  `toggle_bookmark`, `is_bookmarked`).
- The chrome decides what is visible: one page, or up to four side by side in
  split view (draggable dividers), sent to the engine as a layout
  (`apply_layout`). Tabs show at the top or in a side panel; both use the
  same list.
- Sessions are saved to `%APPDATA%\app.pell.browser\session.json` (atomic write),
  and restored lazily: only the active tab loads, the others wait for a click.
  The session also keeps the tab groups (`groups` plus a per-tab `tabGroups`
  index); both are optional in the JSON, so old session files still load.
- History and bookmarks live next to it in `history.json` and `bookmarks.json`.
  The chrome records a visit when a content tab finishes loading
  (`tab-updated` with `finished: true`, http/https only). History panel:
  Ctrl+Y or the History button; bookmarks panel: Ctrl+Shift+B or the
  Bookmarks button; the address field autocompletes from history.
- `static/fixture.html` - a page the smoke test loads, no network needed.

## Sleeping tabs

- `discard` in `engine.rs` closes a tab's webview and forgets it; the chrome keeps the tab entry
  (URL, title) and reopens it on click. This is where the memory wins come from: a discarded tab
  costs nothing.
- The chrome owns the policy: background tabs idle longer than `Sleep after` (10 s / 1 min / 10 min /
  never, kept in localStorage) are discarded every 15 s. Visible tabs never sleep.
- Never discard the last visible tab: WebView2 refuses to create a new child webview once none is
  left (`0x8007139F`), which strands the browser. The visible tab always stays alive.
- `TrySuspend` (the Sleep button) keeps the page's state but does not release measurable memory;
  discard is what frees it.

## Tab groups

- A group is `{ id, name, color, collapsed }` kept in `groups` ($state in the chrome);
  each tab has a `groupId` (`null` = ungrouped). Group ids are local to the chrome;
  the session stores groups as an array and tabs by index (`tabGroups`).
- The top strip and the side panel share the `tabList` snippet: ungrouped tabs
  first, then each group's header (colour, name, collapse, rename, ungroup) over
  its tabs. `group-tabs` is a row in the top strip and a column in the side panel.
- Toolbar: `⊞` puts the active tab in a new group, `⧉` groups every tab by
  hostname (one group per site, named after it, `www.` dropped).
- A collapsed group still shows its active tab; activating a tab expands its group.
- Empty groups are removed when their last tab closes or leaves.

## Platforms

- Windows is the supported platform: WebView2 provides the content engine,
  the ad-blocker request hook, extensions, permission requests, find,
  suspend/resume, the audio-state query and process memory.
- Linux and macOS are kept compiling (`cargo check` in CI) but are not
  feature-complete. Every WebView2 item is behind `#[cfg(windows)]`:
  `com.rs` (module gated in `lib.rs`), the WebView2 half of `blocker.rs`,
  `engine.rs` and `extensions.rs`. On those platforms:
  - tabs, navigation, layouts, popups and downloads use the cross-platform
    Tauri/wry APIs;
  - back/forward/reload are driven through `eval` on the page;
  - the ad blocker does nothing, extension listing returns an empty list and
    installing an extension fails with a clear error;
  - permission requests, find, suspend/resume, the audio-state query and the
    memory reading are no-ops or return a "not supported on this platform"
    error (`memory.rs` has had its non-Windows stub since the start).
- Keep the `ContentEngine` trait as the seam: platform code stays in
  `engine.rs`, the chrome never learns about platforms.
- The Windows-only crates (`webview2-com`, `windows-core`, `windows`) stay
  under `[target.'cfg(windows)'.dependencies]`; never move them to the general
  dependency list.

## Known limits

- Private tabs run in their own WebView2 environment (`PrivateProfile`, wiped
  at startup) with no extensions, and are excluded from the session and the
  history. Their pages do not appear on the main CDP endpoint (separate browser
  process), so they cannot be inspected with the smoke test tooling.
- The private profile's storage is only written to disk when WebView2 flushes
  it; do not conclude "not isolated" from a missing leveldb key.

## Split view and permissions

- The chrome keeps `paneIds` (ordered panes, the active tab is one of them), `ratios` and
  `splitColumn` (side by side or stacked). A tab can join the split by drag and drop on the
  content area (left / right / top / bottom zones), from the tab's right-click menu, or with the
  Split / Add pane buttons. Dragging a divider to the edge removes that pane.
- Permission requests come from WebView2 (`PermissionRequested`) with a deferral: `engine.rs`
  holds the request, emits `permission-request`, and `resolve_permission` answers it on the UI
  thread. The chrome shows a bubble and remembers per-site choices in localStorage.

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
$dest = Join-Path $env:APPDATA "app.pell.browser\Extensions\bitwarden"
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

It needs an interactive desktop session, so it runs manually, never in CI.

## Packaging, CI and updater

- Product name is `Pell`, identifier `app.pell.browser`. Bundles: NSIS
  (per-user, updater path) and MSI (manual deployment), see `src-tauri/tauri.conf.json`.
- `src-tauri/tauri.release.conf.json` turns on `createUpdaterArtifacts`; it is
  merged by the release workflow (`tauri build --config ...`) so local builds
  need no signing key.
- `.github/workflows/ci.yml`: `pnpm install --frozen-lockfile`, `pnpm check`,
  `pnpm build`, `cargo check` on windows-latest. `.github/workflows/release.yml`:
  on `v*` tags, `tauri-action` builds and signs the installers and drafts a
  GitHub release with `latest.json`. CI pins pnpm 10 (the lockfile is v9,
  compatible with newer pnpm).
- Updater: `tauri-plugin-updater` + `tauri-plugin-process` (relaunch), wired in
  `lib.rs`, permissions in `capabilities/default.json`, UI in
  `src/routes/+page.svelte`. The public key is set in `plugins.updater`; the
  private key is `%USERPROFILE%\.tauri\pell.key` and must never be committed.
  The endpoint is this repository's release `latest.json`. Key handling and
  hosting are documented in `README.md`.
- The tag version must match `src-tauri/tauri.conf.json`.

## Playbook

Rules and conventions come from `D:\1-Projets\context-engineering`
(see its `AGENTS.md`).
