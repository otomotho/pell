<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { revealItemInDir } from "@tauri-apps/plugin-opener";
  import { relaunch } from "@tauri-apps/plugin-process";
  import { check, type Update } from "@tauri-apps/plugin-updater";
  import { onMount, tick } from "svelte";

  type Tab = {
    id: number;
    url: string;
    title: string;
    loaded: boolean;
    discarded: boolean;
    lastUsed: number;
    /// Tab group id, `null` when the tab is ungrouped.
    groupId: number | null;
    /// Opened in a throwaway WebView2 profile.
    private: boolean;
    /// The site's icon URL, when it declares one.
    favicon: string | null;
  };
  type TabGroup = { id: number; name: string; color: string; collapsed: boolean };
  type TabInfo = { id: number; url: string; title: string; finished: boolean; favicon: string | null };
  type HistoryEntry = { url: string; title: string; at: number };
  type Rect = { x: number; y: number; width: number; height: number };
  type SessionGroup = { name: string; color: string; collapsed: boolean };
  type Session = {
    tabs: string[];
    active: number | null;
    // Optional: sessions saved before tab groups existed have neither.
    groups?: SessionGroup[];
    tabGroups?: (number | null)[];
  };
  type ExtensionEntry = {
    folder: string;
    path: string;
    name: string;
    id: string | null;
    popup: string | null;
  };
  type Pane = { id: number; rect: Rect };
  type Divider = { position: number; vertical: boolean };
  type NewWindowRequest = {
    tab: number;
    url: string;
    popup: boolean;
    width: number;
    height: number;
  };
  type PermissionAsk = { id: number; tab: number; origin: string; kind: string };
  type FindResult = { tab: number; count: number; active: number };
  type DownloadEntry = {
    id: number;
    tab: number;
    url: string;
    file: string;
    path: string;
    state: "started" | "finished" | "failed";
  };

  const GAP = 6; // pixels left between panes for the divider
  const MIN_RATIO = 0.15;
  const GROUP_COLORS = ["#5b8def", "#98c379", "#e5c07b", "#e06c75", "#c678dd", "#56b6c2"];

  let tabs: Tab[] = $state([]);
  let groups: TabGroup[] = $state([]);
  let nextGroupId = 1;
  let editingGroupId: number | null = $state(null);
  let editingGroupName = $state("");
  // True while a saved session is being reopened: no save until it is complete.
  let restoring = false;
  let activeId: number | null = $state(null);
  let address = $state("");
  let hideSelector = $state("");
  let blocked = $state(0);
  let host: HTMLDivElement;

  let sidebar = $state(localStorage.getItem("sidebar") !== "0");

  // The overflow panel: everything that is not a daily control.
  let menuOpen = $state(false);

  // Background tabs are unloaded after this many seconds of inactivity.
  let sleepAfter = $state(Number(localStorage.getItem("sleep-after") ?? 600));

  // Sites the user keeps awake, whatever the timer says.
  let keepSites: string[] = $state(JSON.parse(localStorage.getItem("keep-sites") ?? "[]"));

  // Memory: what the app tree really uses, and the ceiling to stay under.
  let memory = $state(0);
  let budget = $state(Number(localStorage.getItem("memory-budget") ?? 0));

  // Split view: the panes on screen, in order, and how they are arranged.
  let paneIds: number[] = $state([]);
  let ratios: number[] = $state([]);
  let splitColumn = $state(false);
  // Where a dragged tab would land.
  let dropZone: "left" | "right" | "top" | "bottom" | "center" | null = $state(null);
  // The tab context menu.
  let tabMenu: { x: number; y: number; tabId: number } | null = $state(null);

  let showExtensions = $state(false);
  let extensionEntries: ExtensionEntry[] = $state([]);

  // Ctrl+K: a palette that searches the open tabs by title or URL.
  let switcherOpen = $state(false);
  let switcherQuery = $state("");
  let switcherIndex = $state(0);
  let switcherInput = $state<HTMLInputElement>();

  const switcherResults = $derived(
    tabs.filter((tab) => {
      const query = switcherQuery.trim().toLowerCase();
      return (
        !query ||
        tab.title.toLowerCase().includes(query) ||
        tab.url.toLowerCase().includes(query)
      );
    }),
  );

  function openSwitcher() {
    switcherOpen = true;
    switcherQuery = "";
    switcherIndex = 0;
    tick().then(() => switcherInput?.focus());
  }

  function closeSwitcher() {
    switcherOpen = false;
  }

  async function switcherKey(event: KeyboardEvent) {
    const results = switcherResults;
    if (event.key === "Escape") {
      closeSwitcher();
      return;
    }
    if (event.key === "ArrowDown") {
      event.preventDefault();
      switcherIndex = (switcherIndex + 1) % Math.max(1, results.length);
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      switcherIndex = Math.max(0, switcherIndex - 1);
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      const tab = results[switcherIndex];
      if (tab) {
        closeSwitcher();
        await activate(tab.id);
      }
    }
  }

  async function chooseSwitcherTab(id: number) {
    closeSwitcher();
    await activate(id);
  }
  let extensionInput = $state("");
  let extensionMessage = $state("");
  let extensionBusy = $state(false);

  let updateChecking = $state(false);
  let updateMessage = $state("");
  let pendingUpdate: Update | null = $state.raw(null);

  // History, bookmarks and address-bar suggestions.
  let showHistory = $state(false);
  let showBookmarks = $state(false);
  let historyQuery = $state("");
  let historyEntries: HistoryEntry[] = $state([]);
  let bookmarkEntries: HistoryEntry[] = $state([]);
  let suggestions: HistoryEntry[] = $state([]);
  let suggestionIndex = $state(-1);
  let suggestionsOpen = $state(false);
  let currentBookmarked = $state(false);

  // The permission bubble, and what was remembered per site and kind.
  let permission: PermissionAsk | null = $state(null);
  let permissionPolicy: Record<string, "allow" | "block"> = $state(
    JSON.parse(localStorage.getItem("permission-policy") ?? "{}"),
  );

  // Find bar, driven by WebView2's find session in the active tab.
  let findOpen = $state(false);
  let findQuery = $state("");
  let findCount = $state(0);
  let findActive = $state(-1);
  let sentQuery = "";
  let findTimer: ReturnType<typeof setTimeout> | undefined;
  let findInput = $state<HTMLInputElement>();
  let addressInput = $state<HTMLInputElement>();

  // Downloads reported by the engine's on_download hook.
  let showDownloads = $state(false);
  let downloads: DownloadEntry[] = $state([]);

  // URLs of recently closed tabs, for Ctrl+Shift+T (oldest first).
  let closedStack: string[] = [];

  let hostRect: Rect = $state({ x: 0, y: 0, width: 0, height: 0 });

  function measure() {
    const r = host.getBoundingClientRect();
    hostRect = { x: r.x, y: r.y, width: r.width, height: r.height };
  }

  function contentRect(): Rect {
    return hostRect;
  }

  function visibleIds(): number[] {
    return paneIds.filter((id) => tabs.some((tab) => tab.id === id));
  }

  function equalRatios(n: number): number[] {
    return Array.from({ length: n }, () => 1 / n);
  }

  /// Widths from the ratios, the last one taking the rounding remainder.
  function widths(total: number, n: number): number[] {
    const current = ratios.length === n ? ratios : equalRatios(n);
    const result = current.map((ratio) => total * ratio);
    result[n - 1] = total - result.slice(0, n - 1).reduce((a, b) => a + b, 0);
    return result;
  }

  function layoutModel(): { panes: Pane[]; dividers: Divider[] } {
    const ids = visibleIds();
    if (ids.length === 0) return { panes: [], dividers: [] };
    const r = hostRect;
    if (ids.length === 1) return { panes: [{ id: ids[0], rect: r }], dividers: [] };
    const total = (splitColumn ? r.height : r.width) - GAP * (ids.length - 1);
    const sizes = widths(total, ids.length);
    const panes: Pane[] = [];
    const dividers: Divider[] = [];
    let offset = splitColumn ? r.y : r.x;
    ids.forEach((id, i) => {
      const length = Math.max(1, Math.round(sizes[i]));
      panes.push({
        id,
        rect: splitColumn
          ? { x: r.x, y: Math.round(offset), width: r.width, height: length }
          : { x: Math.round(offset), y: r.y, width: length, height: r.height },
      });
      offset += sizes[i];
      if (i < ids.length - 1) {
        dividers.push({ position: offset, vertical: !splitColumn });
        offset += GAP;
      }
    });
    return { panes, dividers };
  }

  const model = $derived(layoutModel());

  async function applyLayout() {
    if (paneIds.length === 0) return;
    const entries = model.panes.filter((pane) => !tabs.find((t) => t.id === pane.id)?.discarded);
    await invoke("apply_layout", { entries });
  }

  function syncBounds() {
    measure();
    applyLayout().catch(console.error);
  }

  let saveTimer: ReturnType<typeof setTimeout> | undefined;
  function scheduleSave() {
    if (restoring) return;
    clearTimeout(saveTimer);
    saveTimer = setTimeout(() => {
      // Private tabs never touch the session.
      const savable = tabs.filter((t) => !t.private);
      const active = savable.findIndex((t) => t.id === activeId);
      const session: Session = {
        tabs: savable.map((t) => t.url),
        active: active >= 0 ? active : null,
        groups: groups.map(({ name, color, collapsed }) => ({ name, color, collapsed })),
        tabGroups: savable.map((t) => {
          if (t.groupId === null) return null;
          const index = groups.findIndex((g) => g.id === t.groupId);
          return index >= 0 ? index : null;
        }),
      };
      invoke("save_session", { session }).catch(console.error);
    }, 400);
  }

  /// The start page, served next to the app's own assets.
  function startUrl(): string {
    return new URL("start.html", location.href).href;
  }

  async function openTab(input = startUrl(), lazy = false, privateTab = false) {
    if (findOpen) closeFind();
    const info = await invoke<TabInfo>("open_tab", {
      input: lazy ? "about:blank" : input,
      rect: contentRect(),
      private: privateTab,
    });
    tabs.push({
      ...info,
      url: input,
      loaded: !lazy,
      discarded: false,
      lastUsed: Date.now(),
      groupId: null,
      private: privateTab,
      favicon: null,
    });
    autoGroupTabs();
    activeId = info.id;
    paneIds = [info.id];
    ratios = [];
    address = input.endsWith("/start.html") ? "" : input;
    scheduleSave();
  }

  async function activate(id: number) {
    const tab = tabs.find((t) => t.id === id);
    if (!tab) return;
    // The active tab must stay visible: expand its group when it is collapsed.
    if (tab.groupId !== null) {
      const group = groups.find((g) => g.id === tab.groupId);
      if (group?.collapsed) group.collapsed = false;
    }
    // A sleeping tab has no webview left: reopen it and take the new id.
    if (tab.discarded) {
      const info = await invoke<TabInfo>("open_tab", { input: tab.url, rect: contentRect() });
      tabs = tabs.map((t) =>
        t.id === id ? { ...t, id: info.id, discarded: false, loaded: true, lastUsed: Date.now() } : t,
      );
      activeId = info.id;
      address = tab.url;
      await invoke("activate_tab", { id: info.id, rect: contentRect() });
      await applyLayout();
      scheduleSave();
      return;
    }
    if (findOpen && id !== activeId) closeFind();
    if (!paneIds.includes(id)) {
      paneIds = [id];
      ratios = [];
    }
    activeId = id;
    tab.lastUsed = Date.now();
    address = tab.url;
    await invoke("activate_tab", { id, rect: contentRect() });
    if (!tab.loaded) {
      tab.loaded = true;
      await invoke("navigate_tab", { id, input: tab.url });
    }
    await applyLayout();
    scheduleSave();
  }

  async function closeTab(id: number) {
    if (findOpen && id === activeId) closeFind();
    const closing = tabs.find((t) => t.id === id);
    if (closing) {
      closedStack.push(closing.url);
      if (closedStack.length > 10) closedStack.shift();
    }
    // A sleeping tab is already gone from the engine.
    if (!closing?.discarded) await invoke("close_tab", { id });
    tabs = tabs.filter((t) => t.id !== id);
    // A group with no tab left goes away.
    groups = groups.filter((g) => tabs.some((t) => t.groupId === g.id));
    if (paneIds.includes(id)) {
      paneIds = paneIds.filter((other) => other !== id);
      ratios = equalRatios(paneIds.length);
    }
    if (activeId === id) {
      activeId = null;
      if (paneIds[0] !== undefined) await activate(paneIds[0]);
      else if (tabs.length > 0) await activate(tabs[tabs.length - 1].id);
    }
    // The last private tab closed: erase what it left on disk.
    if (!tabs.some((t) => t.private)) {
      invoke("wipe_private_profile").catch(console.error);
    }
    await applyLayout();
    scheduleSave();
  }

  async function toggleSplit() {
    if (activeId === null) return;
    if (paneIds.length > 1) {
      paneIds = [activeId];
      ratios = [];
    } else {
      const other = tabs.find((t) => t.id !== activeId);
      if (!other) return;
      paneIds = [activeId, other.id];
      ratios = equalRatios(2);
    }
    await invoke("activate_tab", { id: activeId, rect: contentRect() });
    await applyLayout();
  }

  async function addPane() {
    if (activeId === null || paneIds.length >= 4) return;
    const next = tabs.find((t) => !paneIds.includes(t.id));
    if (!next) return;
    const count = paneIds.length;
    const kept = ratios.length === count ? ratios.map((ratio) => (ratio * count) / (count + 1)) : [];
    paneIds = [...paneIds, next.id];
    ratios = [...(kept.length === count ? kept : equalRatios(count + 1)), 1 / (count + 1)];
    await applyLayout();
  }

  let drag: { index: number; start: number; startRatios: number[]; vertical: boolean } | null = null;

  function startDrag(event: PointerEvent, index: number, vertical: boolean) {
    drag = { index, start: vertical ? event.clientX : event.clientY, startRatios: [...ratios], vertical };
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  }

  function moveDrag(event: PointerEvent) {
    if (!drag) return;
    const count = visibleIds().length;
    if (count < 2) return;
    const total = (drag.vertical ? hostRect.width : hostRect.height) - GAP * (count - 1);
    const delta = ((drag.vertical ? event.clientX : event.clientY) - drag.start) / total;
    const next = [...drag.startRatios];
    const left = next[drag.index] + delta;
    const right = next[drag.index + 1] - delta;
    const index = drag.index;
    // Dragged to the edge: let that pane go.
    if (right < 0.06) {
      drag = null;
      detachPane(index + 1).catch(console.error);
      return;
    }
    if (left < 0.06) {
      drag = null;
      detachPane(index).catch(console.error);
      return;
    }
    if (left < MIN_RATIO || right < MIN_RATIO) return;
    next[drag.index] = left;
    next[drag.index + 1] = right;
    ratios = next;
    applyLayout().catch(console.error);
  }

  function endDrag() {
    drag = null;
  }

  /// Takes one pane out of the split.
  async function detachPane(index: number) {
    const id = visibleIds()[index];
    if (id === undefined) return;
    paneIds = paneIds.filter((pane) => pane !== id);
    if (activeId === id) {
      activeId = null;
      if (paneIds[0] !== undefined) await activate(paneIds[0]);
    }
    ratios = equalRatios(paneIds.length);
    await applyLayout();
  }

  /// Where a tab dropped on the page should go.
  function zoneAt(event: DragEvent): "left" | "right" | "top" | "bottom" | "center" {
    const r = contentRect();
    const x = (event.clientX - r.x) / r.width;
    const y = (event.clientY - r.y) / r.height;
    if (x < 0.2) return "left";
    if (x > 0.8) return "right";
    if (y < 0.2) return "top";
    if (y > 0.8) return "bottom";
    return "center";
  }

  function dragOver(event: DragEvent) {
    if (!event.dataTransfer?.types.includes("application/x-pell-tab")) return;
    event.preventDefault();
    dropZone = zoneAt(event);
  }

  function dragLeave() {
    dropZone = null;
  }

  async function dropTab(event: DragEvent) {
    event.preventDefault();
    const id = Number(event.dataTransfer?.getData("application/x-pell-tab"));
    const zone = dropZone;
    dropZone = null;
    if (!id || !zone) return;
    await placeTab(id, zone);
  }

  /// Puts a tab in the split, on the asked side (or just activates it).
  async function placeTab(id: number, zone: "left" | "right" | "top" | "bottom" | "center") {
    if (zone === "center") {
      await activate(id);
      return;
    }
    splitColumn = zone === "top" || zone === "bottom";
    if (!paneIds.includes(id)) {
      const at = zone === "left" || zone === "top" ? 0 : paneIds.length;
      const next = [...paneIds];
      next.splice(at, 0, id);
      paneIds = next.slice(0, 4);
      ratios = equalRatios(paneIds.length);
    }
    await activate(id);
  }

  function tabMenuAt(event: MouseEvent, id: number) {
    event.preventDefault();
    tabMenu = { x: event.clientX, y: event.clientY, tabId: id };
  }

  /// Runs a context-menu action on the tab the menu was opened for.
  function runMenu(action: (id: number) => void | Promise<void>) {
    if (!tabMenu) return;
    const id = tabMenu.tabId;
    tabMenu = null;
    Promise.resolve(action(id)).catch(console.error);
  }

  /// Opens the same address in a new tab, ready to be edited.
  async function duplicateTab(id: number) {
    const tab = tabs.find((t) => t.id === id);
    if (!tab) return;
    await openTab(tab.url);
    scheduleSave();
  }

  async function closeOthers(id: number) {
    for (const tab of [...tabs]) {
      if (tab.id !== id) await closeTab(tab.id);
    }
    await activate(id);
  }

  async function navigate(input: string) {
    const trimmed = input.trim();
    if (!trimmed) return;
    suggestionsOpen = false;
    suggestionIndex = -1;
    if (activeId === null) {
      await openTab(trimmed);
      return;
    }
    const tab = tabs.find((t) => t.id === activeId);
    if (tab) {
      tab.url = trimmed;
      tab.loaded = true;
    }
    await invoke("navigate_tab", { id: activeId, input: trimmed });
    scheduleSave();
  }

  async function go(event: Event) {
    event.preventDefault();
    await navigate(address);
  }

  async function back() {
    if (activeId !== null) await invoke("back_tab", { id: activeId });
  }

  async function forward() {
    if (activeId !== null) await invoke("forward_tab", { id: activeId });
  }

  async function reload() {
    if (activeId !== null) await invoke("reload_tab", { id: activeId });
  }

  async function hide(event: Event) {
    event.preventDefault();
    const selector = hideSelector.trim();
    if (activeId === null || !selector) return;
    await invoke("hide_selector", { id: activeId, selector });
    hideSelector = "";
  }

  async function sleep() {
    if (activeId !== null) await invoke("suspend_tab", { id: activeId });
  }

  async function refreshExtensions() {
    extensionEntries = await invoke<ExtensionEntry[]>("extension_entries");
  }

  async function toggleExtensions() {
    showExtensions = !showExtensions;
    if (!showExtensions) return;
    await refreshExtensions();
  }

  async function openPopup(entry: ExtensionEntry) {
    if (!entry.id || !entry.popup) return;
    // Drawn over the page, like Chrome's extension popup; click again to close.
    await invoke("toggle_extension_popup", {
      url: `chrome-extension://${entry.id}/${entry.popup}`,
      rect: contentRect(),
    });
  }

  /// Ask the updater endpoint (see tauri.conf.json) for a newer release.
  async function checkUpdates() {
    if (updateChecking) return;
    updateChecking = true;
    updateMessage = "Checking for updates…";
    try {
      const update = await check();
      if (update) {
        pendingUpdate = update;
        updateMessage = `Update ${update.version} available.`;
      } else {
        pendingUpdate = null;
        updateMessage = "Pell is up to date.";
      }
    } catch (error) {
      pendingUpdate = null;
      updateMessage = `Update check failed: ${error}`;
    } finally {
      updateChecking = false;
    }
  }

  /// Download and install the pending update, then restart into it.
  async function installUpdate() {
    const update = pendingUpdate;
    if (!update || updateChecking) return;
    updateChecking = true;
    updateMessage = `Downloading ${update.version}…`;
    try {
      await update.downloadAndInstall();
      await relaunch();
    } catch (error) {
      updateMessage = `Update failed: ${error}`;
    } finally {
      updateChecking = false;
    }
  }

  // Address-bar autocomplete, backed by the Rust history search.
  let suggestionTimer: ReturnType<typeof setTimeout> | undefined;

  function scheduleSuggestions(query: string) {
    clearTimeout(suggestionTimer);
    const trimmed = query.trim();
    if (!trimmed) {
      suggestions = [];
      suggestionsOpen = false;
      suggestionIndex = -1;
      return;
    }
    suggestionTimer = setTimeout(async () => {
      const found = await invoke<HistoryEntry[]>("search_history", {
        query: trimmed,
        limit: 8,
      });
      // The field may have changed while the search was in flight.
      if (address.trim() !== trimmed) return;
      suggestions = found;
      suggestionsOpen = suggestions.length > 0;
      suggestionIndex = -1;
    }, 120);
  }

  async function chooseSuggestion(entry: HistoryEntry) {
    address = entry.url;
    await navigate(entry.url);
  }

  function addressKeydown(event: KeyboardEvent) {
    if (suggestionsOpen && suggestions.length > 0) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        suggestionIndex = (suggestionIndex + 1) % suggestions.length;
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        suggestionIndex = suggestionIndex <= 0 ? suggestions.length - 1 : suggestionIndex - 1;
        return;
      }
      if (event.key === "Escape") {
        suggestionsOpen = false;
        suggestionIndex = -1;
        return;
      }
      if (event.key === "Enter" && suggestionIndex >= 0) {
        event.preventDefault();
        chooseSuggestion(suggestions[suggestionIndex]);
        return;
      }
    }
    if (event.key === "Enter") {
      event.preventDefault();
      go(event);
    }
  }

  async function loadHistory(query = historyQuery) {
    historyEntries = await invoke<HistoryEntry[]>("search_history", {
      query,
      limit: 200,
    });
  }

  async function toggleHistory() {
    showHistory = !showHistory;
    if (showHistory) {
      showBookmarks = false;
      await loadHistory();
    }
  }

  async function loadBookmarks() {
    bookmarkEntries = await invoke<HistoryEntry[]>("list_bookmarks");
  }

  async function toggleBookmarks() {
    showBookmarks = !showBookmarks;
    if (showBookmarks) {
      showHistory = false;
      await loadBookmarks();
    }
  }

  async function clearHistory() {
    await invoke("clear_history");
    historyEntries = [];
    suggestions = [];
  }

  async function openSaved(entry: HistoryEntry) {
    showHistory = false;
    showBookmarks = false;
    await openTab(entry.url);
  }

  async function removeBookmark(entry: HistoryEntry) {
    await invoke("toggle_bookmark", { url: entry.url, title: entry.title });
    await loadBookmarks();
  }

  async function bookmarkCurrent() {
    if (activeId === null) return;
    const tab = tabs.find((t) => t.id === activeId);
    if (!tab) return;
    currentBookmarked = await invoke<boolean>("toggle_bookmark", {
      url: tab.url,
      title: tab.title,
    });
    if (showBookmarks) await loadBookmarks();
  }

  // Keeps the star in sync with the active tab.
  $effect(() => {
    const tab = tabs.find((t) => t.id === activeId);
    const url = tab?.url ?? "";
    if (!url) {
      currentBookmarked = false;
      return;
    }
    invoke<boolean>("is_bookmarked", { url })
      .then((value) => (currentBookmarked = value))
      .catch(console.error);
  });

  async function installExtension(event: Event) {
    event.preventDefault();
    const input = extensionInput.trim();
    if (!input || extensionBusy) return;
    extensionBusy = true;
    extensionMessage = "Downloading and unpacking…";
    try {
      const id = await invoke<string>("install_extension", { input });
      extensionMessage = `Installed ${id}. Restart to load it.`;
      extensionInput = "";
      await refreshExtensions();
    } catch (error) {
      extensionMessage = `Install failed: ${error}`;
    } finally {
      extensionBusy = false;
    }
  }

  async function removeExtension(entry: ExtensionEntry) {
    const confirmed = confirm(
      `Remove "${entry.name}"?\n\nThis deletes ${entry.path} and cannot be undone.`,
    );
    if (!confirmed) return;
    try {
      await invoke("remove_extension", { folder: entry.folder });
      extensionMessage = `Removed ${entry.name}. Restart to unload it.`;
      await refreshExtensions();
    } catch (error) {
      extensionMessage = `Remove failed: ${error}`;
    }
  }

  async function revealExtension(entry: ExtensionEntry) {
    try {
      await revealItemInDir(entry.path);
    } catch (error) {
      extensionMessage = `Could not open the folder: ${error}`;
    }
  }

  async function restartApp() {
    await invoke("restart_app");
  }

  // Tab groups: a group is a named, coloured bucket of tabs. Ungrouped tabs
  // render first, then each group with its tabs (collapsible).

  // Automatic grouping by what a tab is for, without any AI:
  // a small table of sites and words decides the category.
  const CATEGORIES: { name: string; color: string; match: RegExp }[] = [
    {
      name: "Dev",
      color: "#5b8def",
      match: /github|gitlab|stackoverflow|docs\.rs|crates\.io|npmjs|localhost|127\.0\.0\.1|developer\./,
    },
    { name: "Vidéos", color: "#e05b5b", match: /youtube|netflix|twitch|vimeo|dailymotion/ },
    { name: "Mail", color: "#c9a227", match: /gmail|outlook|proton|mail\./ },
    {
      name: "Shopping",
      color: "#3fa66a",
      match: /amazon|ebay|aliexpress|etsy|cdiscount|fnac|shopify/,
    },
    {
      name: "Social",
      color: "#9b5be0",
      match: /twitter|x\.com|reddit|linkedin|instagram|facebook|tiktok|discord/,
    },
    { name: "Médias", color: "#2aa198", match: /spotify|soundcloud|deezer|jellyfin|plex/ },
    { name: "Lecture", color: "#8a8a93", match: /wikipedia|medium|substack|notion/ },
  ];

  let autoGroups = $state(localStorage.getItem("auto-groups") !== "0");

  function categoryFor(url: string) {
    return CATEGORIES.find((category) => category.match.test(url)) ?? null;
  }

  /// Puts every ungrouped tab in the group of its category.
  /// Never moves a tab out of a group the user made.
  function autoGroupTabs() {
    if (!autoGroups) return;
    let changed = false;
    for (const tab of tabs) {
      if (tab.groupId !== null) continue;
      const category = categoryFor(tab.url);
      if (!category) continue;
      let group = groups.find((g) => g.name === category.name);
      if (!group) {
        group = makeGroup(category.name);
        group.color = category.color;
      }
      tab.groupId = group.id;
      changed = true;
    }
    if (changed) {
      groups = groups.filter((g) => tabs.some((t) => t.groupId === g.id));
      scheduleSave();
    }
  }

  function toggleAutoGroups() {
    autoGroups = !autoGroups;
    localStorage.setItem("auto-groups", autoGroups ? "1" : "0");
    if (autoGroups) autoGroupTabs();
  }

  function makeGroup(name: string): TabGroup {
    groups.push({
      id: nextGroupId++,
      name,
      color: GROUP_COLORS[groups.length % GROUP_COLORS.length],
      collapsed: false,
    });
    return groups[groups.length - 1];
  }

  function ungroupedTabs(): Tab[] {
    return tabs.filter((t) => t.groupId === null || !groups.some((g) => g.id === t.groupId));
  }

  function tabsInGroup(groupId: number): Tab[] {
    return tabs.filter((t) => t.groupId === groupId);
  }

  /// Tabs to render under a group header: all of them, or only the active one
  /// while the group is collapsed, so the active tab never disappears.
  function visibleGroupTabs(groupId: number): Tab[] {
    const members = tabsInGroup(groupId);
    const group = groups.find((g) => g.id === groupId);
    if (!group?.collapsed) return members;
    return members.filter((t) => t.id === activeId);
  }

  function newGroupFromActive() {
    const tab = tabs.find((t) => t.id === activeId);
    if (!tab) return;
    const group = makeGroup(`Group ${groups.length + 1}`);
    tab.groupId = group.id;
    startRename(group);
    scheduleSave();
  }

  function toggleGroup(groupId: number) {
    const group = groups.find((g) => g.id === groupId);
    if (!group) return;
    group.collapsed = !group.collapsed;
    scheduleSave();
  }

  function ungroup(groupId: number) {
    for (const tab of tabs) if (tab.groupId === groupId) tab.groupId = null;
    groups = groups.filter((g) => g.id !== groupId);
    if (editingGroupId === groupId) editingGroupId = null;
    scheduleSave();
  }

  function startRename(group: TabGroup) {
    editingGroupId = group.id;
    editingGroupName = group.name;
  }

  function commitRename() {
    if (editingGroupId === null) return;
    const group = groups.find((g) => g.id === editingGroupId);
    if (group) {
      const name = editingGroupName.trim();
      if (name) group.name = name;
    }
    editingGroupId = null;
    scheduleSave();
  }

  function cancelRename() {
    editingGroupId = null;
  }

  function focusOnMount(node: HTMLInputElement) {
    node.focus();
    node.select();
  }

  function hostOf(url: string): string | null {
    try {
      const parsed = new URL(url);
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
      return parsed.hostname.replace(/^www\./, "");
    } catch {
      return null;
    }
  }

  /// One click: every web tab joins a group named after its hostname.
  function groupBySite() {
    for (const tab of tabs) {
      const site = hostOf(tab.url);
      if (!site) {
        tab.groupId = null;
        continue;
      }
      const existing = groups.find((g) => g.name.toLowerCase() === site.toLowerCase());
      tab.groupId = (existing ?? makeGroup(site)).id;
    }
    // Manual groups that ended up empty are dropped.
    groups = groups.filter((g) => tabs.some((t) => t.groupId === g.id));
    scheduleSave();
  }

  async function answerPermission(allow: boolean, remember: boolean) {
    if (!permission) return;
    if (remember) {
      permissionPolicy[`${permission.origin}|${permission.kind}`] = allow ? "allow" : "block";
      localStorage.setItem("permission-policy", JSON.stringify(permissionPolicy));
    }
    const id = permission.id;
    permission = null;
    await invoke("resolve_permission", { id, allow });
  }

  async function restoreSession() {
    const session = await invoke<Session | null>("load_session");
    if (!session || session.tabs.length === 0) {
      await openTab();
      return;
    }
    restoring = true;
    try {
      for (const url of session.tabs) {
        await openTab(url, true);
      }
      groups = (session.groups ?? []).map((group) => ({
        id: nextGroupId++,
        name: group.name || "Group",
        color: group.color || GROUP_COLORS[0],
        collapsed: !!group.collapsed,
      }));
      const indices = session.tabGroups ?? [];
      tabs = tabs.map((tab, index) => {
        const groupIndex = indices[index];
        if (groupIndex === null || groupIndex === undefined) return tab;
        const group = groups[groupIndex];
        return group ? { ...tab, groupId: group.id } : tab;
      });
      const index = Math.min(session.active ?? 0, tabs.length - 1);
      await activate(tabs[index].id);
    } finally {
      restoring = false;
    }
    scheduleSave();
  }

  function focusAddress() {
    addressInput?.focus();
    addressInput?.select();
  }

  async function newTab() {
    await openTab();
    await tick();
    focusAddress();
  }

  async function cycleTab(delta: number) {
    if (tabs.length < 2) return;
    const index = tabs.findIndex((t) => t.id === activeId);
    const next = (index + delta + tabs.length) % tabs.length;
    await activate(tabs[next].id);
  }

  async function jumpToTab(position: number) {
    const tab = tabs[position];
    if (tab) await activate(tab.id);
  }

  async function reopenClosed() {
    const url = closedStack.pop();
    if (url) await openTab(url);
  }

  async function closeActive() {
    if (activeId !== null) await closeTab(activeId);
  }

  function openFind() {
    if (activeId === null) return;
    findOpen = true;
    findQuery = "";
    sentQuery = "";
    findCount = 0;
    findActive = -1;
    tick().then(() => findInput?.focus());
  }

  function closeFind() {
    findOpen = false;
    findQuery = "";
    sentQuery = "";
    findCount = 0;
    findActive = -1;
    clearTimeout(findTimer);
    if (activeId !== null) invoke("stop_find", { id: activeId }).catch(console.error);
  }

  // Typing in the find bar starts (or restarts) the search, debounced.
  function runFind() {
    if (!findOpen || activeId === null) return;
    const query = findQuery;
    clearTimeout(findTimer);
    if (!query) {
      sentQuery = "";
      invoke("stop_find", { id: activeId }).catch(console.error);
      return;
    }
    findTimer = setTimeout(() => {
      sentQuery = query;
      invoke("find_in_page", { id: activeId, query, forward: true }).catch(console.error);
    }, 120);
  }

  function stepFind(forward: boolean) {
    if (!findOpen || activeId === null || !findQuery) return;
    clearTimeout(findTimer);
    sentQuery = findQuery;
    invoke("find_in_page", { id: activeId, query: findQuery, forward }).catch(console.error);
  }

  // Chrome shortcuts. They only fire while the chrome webview has focus:
  // once a page (child webview) is clicked, keys go to the page instead.
  function onKeydown(event: KeyboardEvent) {
    if (!(event.ctrlKey || event.metaKey)) return;
    const key = event.key.toLowerCase();
    let handled = true;
    if (event.shiftKey && key === "t") void reopenClosed();
    else if (event.shiftKey && key === "n") void openTab("about:blank", false, true);
    else if (event.shiftKey && key === "b") void toggleBookmarks().catch(console.error);
    else if (event.shiftKey && key === "tab") void cycleTab(-1);
    else if (key === "tab") void cycleTab(1);
    else if (key === "t") void newTab();
    else if (key === "w") void closeActive();
    else if (key === "l") focusAddress();
    else if (key === "k") openSwitcher();
    else if (key === "y") void toggleHistory().catch(console.error);
    else if (key === "f") {
      if (findOpen) findInput?.focus();
      else openFind();
    } else if (/^[1-9]$/.test(key)) void jumpToTab(Number(key) - 1);
    else handled = false;
    if (handled) {
      event.preventDefault();
      event.stopPropagation();
    }
  }

  function siteOf(url: string): string {
    try {
      return new URL(url).hostname;
    } catch {
      return "";
    }
  }

  function keepActiveSite() {
    const tab = tabs.find((t) => t.id === activeId);
    if (!tab) return;
    const host = siteOf(tab.url);
    if (!host) return;
    keepSites = keepSites.includes(host)
      ? keepSites.filter((kept) => kept !== host)
      : [...keepSites, host];
    localStorage.setItem("keep-sites", JSON.stringify(keepSites));
  }

  /// Whether a tab may be unloaded right now: no kept site, download or sound.
  async function canSleep(tab: Tab): Promise<boolean> {
    if (keepSites.includes(siteOf(tab.url))) return false;
    if (downloads.some((d) => d.tab === tab.id && d.state === "started")) return false;
    if (await invoke<boolean>("tab_playing_audio", { id: tab.id }).catch(() => false)) return false;
    return true;
  }

  async function sleepTab(id: number) {
    await invoke("discard_tab", { id });
    tabs = tabs.map((t) => (t.id === id ? { ...t, discarded: true, loaded: false } : t));
  }

  async function discardIdleTabs() {
    memory = await invoke<number>("memory_usage").catch(() => memory);

    if (sleepAfter > 0) {
      const visible = new Set(visibleIds());
      for (const tab of [...tabs]) {
        if (visible.has(tab.id) || tab.discarded) continue;
        if (Date.now() - tab.lastUsed < sleepAfter * 1000) continue;
        if (!(await canSleep(tab))) continue;
        await sleepTab(tab.id);
      }
    }

    if (budget > 0) {
      // Least recently used first, until the app fits under its ceiling.
      const visible = new Set(visibleIds());
      const skipped = new Set<number>();
      while (memory > budget * 1024 * 1024) {
        const next = [...tabs]
          .filter((t) => !visible.has(t.id) && !t.discarded && !skipped.has(t.id))
          .sort((a, b) => a.lastUsed - b.lastUsed)[0];
        if (!next) break;
        if (!(await canSleep(next))) {
          skipped.add(next.id);
          continue;
        }
        await sleepTab(next.id);
        memory = await invoke<number>("memory_usage").catch(() => memory);
      }
    }
  }

  /// Unloads every tab that is not on screen right now.
  async function sleepTheRest() {
    const visible = new Set(visibleIds());
    for (const tab of [...tabs]) {
      if (visible.has(tab.id) || tab.discarded) continue;
      await sleepTab(tab.id);
    }
  }

  onMount(() => {
    measure();
    restoreSession().catch(console.error);
    invoke<number>("memory_usage").then((bytes) => (memory = bytes)).catch(console.error);
    invoke<number>("blocked_count").then((count) => (blocked = count)).catch(console.error);

    const observer = new ResizeObserver(syncBounds);
    observer.observe(host);
    const idleTimer = setInterval(discardIdleTabs, 15_000);
    window.addEventListener("resize", syncBounds);
    window.addEventListener("keydown", onKeydown);

    const stopTabUpdates = listen<TabInfo>("tab-updated", (event) => {
      tabs = tabs.map((t) =>
        t.id === event.payload.id
          ? {
              ...t,
              title: event.payload.title,
              url: t.loaded ? event.payload.url : t.url,
              favicon: event.payload.favicon ?? t.favicon,
            }
          : t,
      );
      if (activeId === event.payload.id)
        address = event.payload.url.endsWith("/start.html") ? "" : event.payload.url;
      autoGroupTabs();
      // Only a finished page load is a visit: `tab-updated` fires on start too.
      // Private tabs leave no trace in the history.
      const isPrivate = tabs.find((t) => t.id === event.payload.id)?.private ?? false;
      if (!isPrivate && event.payload.finished && /^https?:/.test(event.payload.url)) {
        invoke("record_visit", {
          url: event.payload.url,
          title: event.payload.title,
        }).catch(console.error);
      }
      scheduleSave();
    });
    const stopAdUpdates = listen<number>("ad-blocked", () => {
      blocked += 1;
    });
    // target=_blank / window.open from a page: the engine denied the OS
    // window, the chrome opens a tab instead.
    const stopNewWindows = listen<NewWindowRequest>("new-window", (event) => {
      const { url, popup, width, height } = event.payload;
      // window.open with a size is a popup; a plain target=_blank is a tab.
      if (popup && url.startsWith("chrome-extension://")) {
        // Extension popups belong over the page, not in a window.
        invoke("toggle_extension_popup", { url, rect: contentRect() }).catch(console.error);
      } else if (popup) {
        invoke("open_popup", { url, width, height }).catch(console.error);
      } else {
        openTab(url).catch(console.error);
      }
    });
    const stopFindResults = listen<FindResult>("find-result", (event) => {
      if (!findOpen || event.payload.tab !== activeId) return;
      findCount = event.payload.count;
      findActive = event.payload.active;
    });
    const stopDownloads = listen<DownloadEntry>("download-updated", (event) => {
      const item = event.payload;
      const index = downloads.findIndex((entry) => entry.id === item.id);
      if (index >= 0) downloads[index] = item;
      else downloads = [item, ...downloads];
    });
    // A site asks for camera, notifications...: answer silently if the choice
    // was remembered, otherwise show the bubble.
    const stopPermissions = listen<PermissionAsk>("permission-request", (event) => {
      const request = event.payload;
      const decision = permissionPolicy[`${request.origin}|${request.kind}`];
      if (decision) {
        invoke("resolve_permission", { id: request.id, allow: decision === "allow" }).catch(
          console.error,
        );
        return;
      }
      permission = request;
    });

    return () => {
      observer.disconnect();
      clearInterval(idleTimer);
      window.removeEventListener("resize", syncBounds);
      window.removeEventListener("keydown", onKeydown);
      stopTabUpdates.then((unlisten) => unlisten());
      stopAdUpdates.then((unlisten) => unlisten());
      stopNewWindows.then((unlisten) => unlisten());
      stopFindResults.then((unlisten) => unlisten());
      stopDownloads.then((unlisten) => unlisten());
      stopPermissions.then((unlisten) => unlisten());
    };
  });
</script>

{#snippet tabButton(tab: Tab)}
  <button
    class="tab"
    class:active={tab.id === activeId}
    class:split={paneIds.includes(tab.id)}
    class:sleeping={tab.discarded}
    class:private={tab.private}
    draggable="true"
    ondragstart={(e) => {
      e.dataTransfer?.setData("application/x-pell-tab", String(tab.id));
      if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
    }}
    oncontextmenu={(e) => tabMenuAt(e, tab.id)}
    onclick={() => activate(tab.id)}
    onmousedown={(e) => {
      if (e.button === 1) e.preventDefault();
    }}
    onauxclick={(e) => {
      // Middle click closes the tab.
      if (e.button === 1) {
        e.preventDefault();
        closeTab(tab.id);
      }
    }}
    title={tab.discarded ? `${tab.url} (asleep)` : tab.url}
  >
    {#if tab.favicon}
      <img class="favicon" src={tab.favicon} alt="" />
    {:else}
      <span class="favicon fallback">{(tab.title || "?").charAt(0).toUpperCase()}</span>
    {/if}
    {#if tab.private}<span class="badge">🕶</span>{/if}
    {#if tab.discarded}<span class="zzz">💤</span>{/if}
    <span class="title">{tab.title || "New tab"}</span>
    <span
      class="close"
      role="button"
      tabindex="0"
      onclick={(e) => {
        e.stopPropagation();
        closeTab(tab.id);
      }}
      onkeydown={(e) => e.key === "Enter" && closeTab(tab.id)}
    >
      ×
    </span>
  </button>
{/snippet}

{#snippet groupHeader(group: TabGroup)}
  <div class="group-head" style="--group-color: {group.color}">
    <button
      class="group-toggle"
      type="button"
      onclick={() => toggleGroup(group.id)}
      title={group.collapsed ? "Expand group" : "Collapse group"}
    >{group.collapsed ? "▸" : "▾"}</button>
    <span class="group-dot" style="background: {group.color}"></span>
    {#if editingGroupId === group.id}
      <input
        class="group-rename"
        bind:value={editingGroupName}
        use:focusOnMount
        spellcheck="false"
        onkeydown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            commitRename();
          } else if (e.key === "Escape") {
            e.preventDefault();
            cancelRename();
          }
        }}
        onblur={commitRename}
      />
    {:else}
      <button class="group-name" type="button" onclick={() => toggleGroup(group.id)}>{group.name}</button>
    {/if}
    <span class="group-count">{tabsInGroup(group.id).length}</span>
    <button class="group-action" type="button" onclick={() => startRename(group)} title="Rename group">✎</button>
    <button class="group-action" type="button" onclick={() => ungroup(group.id)} title="Ungroup">×</button>
  </div>
{/snippet}

{#snippet tabList()}
  {#each ungroupedTabs() as tab (tab.id)}
    {@render tabButton(tab)}
  {/each}
  {#each groups as group (group.id)}
    <div class="group" style="--group-color: {group.color}">
      {@render groupHeader(group)}
      {#if visibleGroupTabs(group.id).length > 0}
        <div class="group-tabs">
          {#each visibleGroupTabs(group.id) as tab (tab.id)}
            {@render tabButton(tab)}
          {/each}
        </div>
      {/if}
    </div>
  {/each}
  <button id="new-tab" class="new" onclick={() => newTab()} title="New tab">+</button>
  <button id="new-private" class="new" onclick={() => openTab("about:blank", false, true)} title="New private tab">🕶</button>
{/snippet}

<div class="shell">
  {#if switcherOpen}
    <div class="switcher" role="dialog" tabindex="-1" aria-label="Switch tab">
      <input
        id="switcher-input"
        bind:this={switcherInput}
        bind:value={switcherQuery}
        placeholder="Switch tab…"
        spellcheck="false"
        oninput={() => (switcherIndex = 0)}
        onkeydown={switcherKey}
      />
      <ul>
        {#each switcherResults as tab, index (tab.id)}
          <li>
            <button class:selected={index === switcherIndex} onclick={() => chooseSwitcherTab(tab.id)}>
              <span class="switcher-title">{tab.title || "New tab"}</span>
              <span class="switcher-url">{tab.url}</span>
            </button>
          </li>
        {:else}
          <li class="muted">No tab matches.</li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if tabMenu}
    <div class="context-bar" role="menu">
      <span class="context-tab">
        {tabs.find((t) => t.id === tabMenu?.tabId)?.title ?? "Tab"}
      </span>
      <button type="button" onclick={() => runMenu((id) => placeTab(id, "left"))}>Split left</button>
      <button type="button" onclick={() => runMenu((id) => placeTab(id, "right"))}>Split right</button>
      <button type="button" onclick={() => runMenu((id) => placeTab(id, "top"))}>Split above</button>
      <button type="button" onclick={() => runMenu((id) => placeTab(id, "bottom"))}>Split below</button>
      <button type="button" onclick={() => runMenu((id) => duplicateTab(id))}>Duplicate</button>
      <button type="button" onclick={() => runMenu((id) => closeTab(id))}>Close</button>
      <button type="button" onclick={() => runMenu((id) => closeOthers(id))}>Close others</button>
      <button type="button" class="context-done" onclick={() => (tabMenu = null)}>Done</button>
    </div>
  {/if}

  {#if !sidebar}
    <nav class="tabs">{@render tabList()}</nav>
  {/if}

  <div class="middle">
    {#if sidebar}
      <aside class="side">{@render tabList()}</aside>
    {/if}

    <div class="main">
      <div class="bar">
        <svg class="brand" viewBox="0 0 512 512" aria-hidden="true">
          <defs>
            <linearGradient id="brand-mist" x1="0" y1="0" x2="0.7" y2="1">
              <stop offset="0" stop-color="#c7caff" />
              <stop offset="1" stop-color="#8f94e6" />
            </linearGradient>
          </defs>
          <rect width="512" height="512" rx="116" fill="#17171b" />
          <ellipse cx="256" cy="268" rx="148" ry="128" fill="url(#brand-mist)" />
          <ellipse cx="288" cy="232" rx="96" ry="76" fill="#eef0ff" opacity="0.35" />
        </svg>
        <button id="back" type="button" onclick={back} disabled={activeId === null} title="Back">←</button>
        <button id="forward" type="button" onclick={forward} disabled={activeId === null} title="Forward">→</button>
        <button id="reload" type="button" onclick={reload} disabled={activeId === null} title="Reload">⟳</button>
        <div class="address-wrap">
          <span class="address-icon" aria-hidden="true">⌕</span>
          <input
            id="address"
            bind:this={addressInput}
            value={address}
            placeholder="Address or search"
            spellcheck="false"
            autocomplete="off"
            oninput={(event) => {
              address = (event.currentTarget as HTMLInputElement).value;
              scheduleSuggestions(address);
            }}
            onkeydown={addressKeydown}
            onblur={() => (suggestionsOpen = false)}
          />
          <button
            id="bookmark-page"
            type="button"
            class="address-star"
            class:on={currentBookmarked}
            onclick={bookmarkCurrent}
            disabled={activeId === null}
            title="Bookmark this page"
          >{currentBookmarked ? "★" : "☆"}</button>
        </div>
        <button
          id="menu-toggle"
          type="button"
          class:on={menuOpen}
          onclick={() => (menuOpen = !menuOpen)}
          title="More"
        >⋯</button>
      {#if menuOpen}
        <div class="menu">
          <section class="menu-section">
            <h3>Open</h3>
            <div class="row">
              <button id="menu-new-tab" type="button" onclick={() => { newTab(); menuOpen = false; }}>New tab</button>
              <button id="menu-new-private" type="button" onclick={() => { openTab("about:blank", false, true); menuOpen = false; }}>New private tab</button>
            </div>
          </section>
          <section class="menu-section">
            <h3>Page</h3>
            <div class="row">
              <input
                id="hide-input"
                bind:value={hideSelector}
                placeholder="Hide a selectorâ€¦"
                spellcheck="false"
                onkeydown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    hide(e);
                  }
                }}
              />
              <button id="hide-button" type="button" onclick={hide} disabled={activeId === null}>Hide</button>
            </div>
            <div class="row">
              <button id="sleep" type="button" onclick={sleep} disabled={activeId === null}>Sleep</button>
              <button id="sleep-rest" type="button" onclick={sleepTheRest} disabled={tabs.length < 2}>Sleep rest</button>
              <button
                id="keep-site"
                type="button"
                class:on={keepSites.includes(siteOf(tabs.find((t) => t.id === activeId)?.url ?? ""))}
                onclick={keepActiveSite}
                disabled={activeId === null}>Keep site awake</button
              >
            </div>
          </section>

          <section class="menu-section">
            <h3>Layout</h3>
            <div class="row">
              <button id="sidebar" type="button" class:on={sidebar} onclick={() => { sidebar = !sidebar; localStorage.setItem("sidebar", sidebar ? "1" : "0"); }}>Sidebar</button>
              <button id="split" type="button" onclick={toggleSplit} disabled={activeId === null || tabs.length < 2}>Split</button>
              <button id="add-pane" type="button" onclick={addPane} disabled={paneIds.length < 2 || paneIds.length >= 4}>Add pane</button>
            </div>
          </section>

          <section class="menu-section">
            <h3>Tabs</h3>
            <div class="row">
              <button id="new-group" type="button" onclick={newGroupFromActive} disabled={activeId === null}>New group</button>
              <button id="group-by-site" type="button" onclick={groupBySite} disabled={tabs.length < 2}>Group by site</button>
              <button id="auto-groups" type="button" class:on={autoGroups} onclick={toggleAutoGroups}>Auto group</button>
            </div>
          </section>

          <section class="menu-section">
            <h3>Panels</h3>
            <div class="row">
              <button id="extensions-toggle" type="button" onclick={() => { toggleExtensions(); menuOpen = false; }}>Extensions</button>
              <button id="history-toggle" type="button" onclick={() => { toggleHistory(); menuOpen = false; }}>History</button>
              <button id="bookmarks-toggle" type="button" onclick={() => { toggleBookmarks(); menuOpen = false; }}>Bookmarks</button>
              <button id="downloads-toggle" type="button" onclick={() => { showDownloads = !showDownloads; menuOpen = false; }}>
                Downloads{downloads.length > 0 ? ` (${downloads.length})` : ""}
              </button>
            </div>
          </section>

          <section class="menu-section">
            <h3>Memory</h3>
            <div class="row">
              <label>
                Sleep after
                <select id="sleep-after" bind:value={sleepAfter} onchange={() => localStorage.setItem("sleep-after", String(sleepAfter))}>
                  <option value={10}>10 s</option>
                  <option value={60}>1 min</option>
                  <option value={600}>10 min</option>
                  <option value={0}>never</option>
                </select>
              </label>
              <label>
                Budget
                <input id="memory-budget" type="number" min="0" step="128" bind:value={budget} onchange={() => localStorage.setItem("memory-budget", String(budget))} />
                MB
              </label>
            </div>
            <p class="stat">
              <span id="memory" title="Memory used by Pell">{Math.round(memory / 1024 / 1024)} MB</span>
              in use Â·
              <span id="blocked">Ads blocked: {blocked}</span>
              {#if updateMessage}<span id="update-status">Â· {updateMessage}</span>{/if}
            </p>
          </section>

          <section class="menu-section">
            <h3>Updates</h3>
            <div class="row">
              <button id="check-updates" type="button" onclick={checkUpdates} disabled={updateChecking}>Check for updates</button>
              {#if pendingUpdate}
                <button id="install-update" type="button" onclick={installUpdate} disabled={updateChecking}>Install & restart</button>
              {/if}
            </div>
          </section>

          <section class="menu-section shortcuts-section">
            <h3>Shortcuts</h3>
            <div class="shortcuts">
              <span><kbd>Ctrl</kbd><kbd>T</kbd> new tab</span>
              <span><kbd>Ctrl</kbd><kbd>W</kbd> close</span>
              <span><kbd>Ctrl</kbd><kbd>L</kbd> address</span>
              <span><kbd>Ctrl</kbd><kbd>F</kbd> find</span>
              <span><kbd>Ctrl</kbd><kbd>K</kbd> switch tab</span>
              <span><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>T</kbd> reopen</span>
              <span><kbd>Ctrl</kbd><kbd>Y</kbd> history</span>
              <span><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>N</kbd> private</span>
            </div>
          </section>
        </div>
      {/if}
      </div>

      {#if suggestionsOpen && suggestions.length > 0}
        <ul class="suggestions">
          {#each suggestions as entry, index (entry.url + entry.at)}
            <li>
              <button
                type="button"
                class:selected={index === suggestionIndex}
                onmousedown={(event) => event.preventDefault()}
                onclick={() => chooseSuggestion(entry)}
              >
                <span class="suggestion-title">{entry.title || entry.url}</span>
                <span class="suggestion-url">{entry.url}</span>
              </button>
            </li>
          {/each}
        </ul>
      {/if}

      {#if permission}
        <div class="permission" role="alertdialog" aria-label="Site permission">
          <span class="permission-site">{permission.origin}</span>
          <span>wants to use <strong>{permission.kind}</strong></span>
          <span class="permission-actions">
            <button id="permission-allow" type="button" onclick={() => answerPermission(true, false)}>Allow</button>
            <button id="permission-block" type="button" onclick={() => answerPermission(false, false)}>Block</button>
            <button id="permission-always" type="button" onclick={() => answerPermission(true, true)}>Always allow</button>
            <button id="permission-never" type="button" onclick={() => answerPermission(false, true)}>Always block</button>
          </span>
        </div>
      {/if}

      {#if findOpen}
        <div class="find">
          <input
            id="find-input"
            bind:this={findInput}
            bind:value={findQuery}
            placeholder="Find in page"
            spellcheck="false"
            oninput={runFind}
            onkeydown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                stepFind(!e.shiftKey);
              } else if (e.key === "Escape") {
                e.preventDefault();
                closeFind();
              }
            }}
          />
          <span id="find-count" class="count">
            {#if findQuery && findCount === 0}0{:else if findCount > 0}{findActive > 0 ? `${findActive}/${findCount}` : findCount}{/if}
          </span>
          <button type="button" onclick={() => stepFind(false)} title="Previous match" disabled={!findQuery}>↑</button>
          <button type="button" onclick={() => stepFind(true)} title="Next match" disabled={!findQuery}>↓</button>
          <button type="button" onclick={closeFind} title="Close find">×</button>
        </div>
      {/if}

      {#if showHistory}
        <section class="panel">
          <div class="panel-head">
            <input
              class="panel-search"
              value={historyQuery}
              oninput={(event) => {
                historyQuery = (event.currentTarget as HTMLInputElement).value;
                loadHistory(historyQuery);
              }}
              placeholder="Search history…"
              spellcheck="false"
              autocomplete="off"
            />
            <button type="button" onclick={clearHistory}>Clear history</button>
            <button type="button" onclick={toggleHistory}>Close</button>
          </div>
          <ul>
            {#each historyEntries as entry (entry.url + entry.at)}
              <li>
                <button type="button" class="entry" onclick={() => openSaved(entry)} title={entry.url}>
                  <span class="entry-title">{entry.title || entry.url}</span>
                  <span class="entry-url">{entry.url}</span>
                </button>
              </li>
            {:else}
              <li class="muted">No history yet.</li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if showBookmarks}
        <section class="panel">
          <div class="panel-head">
            <span class="panel-title">Bookmarks</span>
            <button type="button" onclick={bookmarkCurrent} disabled={activeId === null}>
              {currentBookmarked ? "Remove this page" : "Bookmark this page"}
            </button>
            <button type="button" onclick={toggleBookmarks}>Close</button>
          </div>
          <ul>
            {#each bookmarkEntries as entry (entry.url)}
              <li class="bookmark">
                <button type="button" class="entry" onclick={() => openSaved(entry)} title={entry.url}>
                  <span class="entry-title">{entry.title || entry.url}</span>
                  <span class="entry-url">{entry.url}</span>
                </button>
                <button type="button" class="remove" onclick={() => removeBookmark(entry)} title="Remove bookmark">×</button>
              </li>
            {:else}
              <li class="muted">No bookmarks yet.</li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if showExtensions}
        <section class="extensions">
          <form class="install" onsubmit={installExtension}>
            <input
              bind:value={extensionInput}
              placeholder="Chrome Web Store URL or extension id"
              spellcheck="false"
            />
            <button type="submit" disabled={extensionBusy || !extensionInput.trim()}>
              {extensionBusy ? "Installing…" : "Install"}
            </button>
            <button type="button" onclick={restartApp} title="Restart to load installed extensions">
              Restart
            </button>
          </form>
          <p class="limits">
            The download comes from Google's official update endpoint and the CRX header is checked
            against the id. The CRX signature is not verified.
          </p>
          {#each extensionEntries as entry (entry.folder)}
            <div class="extension">
              <span class="ext-text">
                <span>{entry.name}</span>
                <span class="ext-id">{entry.id ?? "not loaded"}</span>
              </span>
              <span class="ext-actions">
                <button
                  class="popup"
                  data-name={entry.folder}
                  disabled={!entry.id || !entry.popup}
                  onclick={() => openPopup(entry)}
                >
                  Popup
                </button>
                <button class="folder" data-name={entry.folder} onclick={() => revealExtension(entry)}>
                  Folder
                </button>
                <button class="remove" data-name={entry.folder} onclick={() => removeExtension(entry)}>
                  Remove
                </button>
              </span>
            </div>
          {:else}
            <p>No extension in the Extensions folder.</p>
          {/each}
          {#if extensionMessage}
            <p class="message">{extensionMessage}</p>
          {/if}
        </section>
      {/if}

      {#if showDownloads}
        <section class="downloads">
          {#each downloads as item (item.id)}
            <div class="download" data-id={item.id}>
              <span class="file" title={item.url}>{item.file || item.url}</span>
              <span class="state">{item.state}</span>
              <span class="path" title={item.path}>{item.path}</span>
            </div>
          {:else}
            <p>No download yet.</p>
          {/each}
        </section>
      {/if}

      <div
        class="content"
        role="tabpanel"
        tabindex="-1"
        bind:this={host}
        ondragover={dragOver}
        ondragleave={dragLeave}
        ondrop={dropTab}
      >
        {#each model.dividers as divider, index (index)}
          <div
            class="divider"
            class:vertical={divider.vertical}
            style={divider.vertical
              ? `left:${divider.position - hostRect.x - GAP / 2}px`
              : `top:${divider.position - hostRect.y - GAP / 2}px`}
            onpointerdown={(e) => startDrag(e, index, divider.vertical)}
            onpointermove={moveDrag}
            onpointerup={endDrag}
            role="separator"
            aria-orientation={divider.vertical ? "vertical" : "horizontal"}
          ></div>
        {/each}
        {#if dropZone}
          <div class="drop-zone {dropZone}"></div>
        {/if}
        {#if activeId === null}
          <p class="empty">No tab open.</p>
        {/if}
      </div>
    </div>
  </div>
</div>

<style>
  :global(html, body) {
    margin: 0;
    height: 100%;
    overflow: hidden;
  }

  :global(:root) {
    font-family: Inter, "Segoe UI", system-ui, sans-serif;
    font-size: 14px;
    color: #e6e6e6;
    background: #1b1b1f;
  }

  .shell {
    display: flex;
    flex-direction: column;
    height: 100vh;
  }

  .middle {
    display: flex;
    flex: 1;
    min-height: 0;
  }

  .main {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
  }

  .tabs {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 6px 8px;
    background: #17171b;
    border-bottom: 1px solid #222228;
    overflow-x: auto;
  }

  .side {
    display: flex;
    flex-direction: column;
    gap: 3px;
    width: 220px;
    padding: 8px;
    background: #17171b;
    border-right: 1px solid #222228;
    overflow-y: auto;
  }

  .tab {
    display: flex;
    align-items: center;
    gap: 6px;
    max-width: 210px;
    height: 30px;
    padding: 0 10px;
    border: 1px solid transparent;
    border-radius: 8px;
    background: transparent;
    color: #9a9aa3;
    cursor: pointer;
    font: inherit;
    text-align: left;
    transition: background 0.15s, color 0.15s;
  }

  .tab:hover {
    background: #1f1f25;
    color: #d6d6dc;
  }

  .tab.active {
    background: #26262c;
    border-color: #303038;
    color: #fff;
  }

  .tab.split {
    outline: 1px dashed #5b8def;
  }

  .tab.sleeping {
    opacity: 0.5;
  }

  .tab.private {
    border-style: dashed;
    border-color: #5b4a8a;
  }

  .badge {
    font-size: 11px;
  }

  .favicon {
    flex: 0 0 auto;
    width: 14px;
    height: 14px;
    border-radius: 3px;
  }

  .favicon.fallback {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: #2f2f36;
    color: #c9c9d0;
    font-size: 9px;
    font-weight: 600;
  }

  .zzz {
    font-size: 11px;
  }

  .title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .close {
    padding: 0 4px;
    border-radius: 4px;
    opacity: 0;
  }

  .tab:hover .close,
  .tab.active .close {
    opacity: 1;
  }

  .close:hover {
    background: #333338;
  }

  .new {
    height: 30px;
    padding: 0 10px;
    border: none;
    border-radius: 8px;
    background: transparent;
    color: #9a9aa3;
    font-size: 16px;
    cursor: pointer;
  }

  .new:hover {
    background: #1f1f25;
    color: #fff;
  }

  /* Tab groups: header above its tabs, horizontal in the top strip and
     vertical in the side panel. */
  .group {
    display: flex;
    flex: none;
    flex-direction: column;
    gap: 2px;
    padding-left: 4px;
    border-left: 2px solid var(--group-color, #5b8def);
  }

  .group-head {
    display: flex;
    align-items: center;
    gap: 3px;
    padding: 2px 2px 2px 4px;
    color: #b9b9c0;
    font-size: 12px;
    white-space: nowrap;
  }

  .group-toggle,
  .group-name,
  .group-action {
    padding: 1px 4px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }

  .group-toggle:hover,
  .group-name:hover,
  .group-action:hover {
    background: #26262c;
  }

  .group-name {
    max-width: 130px;
    overflow: hidden;
    font-weight: 600;
    text-overflow: ellipsis;
  }

  .group-dot {
    flex: none;
    width: 8px;
    height: 8px;
    border-radius: 50%;
  }

  .group-count {
    color: #77777f;
  }

  .group-rename {
    width: 110px;
    padding: 1px 4px;
    border: 1px solid #5b8def;
    border-radius: 4px;
    background: #101014;
    color: inherit;
    font: inherit;
    outline: none;
  }

  .group-tabs {
    display: flex;
    flex-direction: row;
    gap: 2px;
  }

  .side .group {
    width: 100%;
  }

  .side .group-tabs {
    flex-direction: column;
  }

  .bar {
    position: relative;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    padding: 6px 10px;
    background: #1b1b1f;
    border-bottom: 1px solid #222228;
  }

  .brand {
    flex: 0 0 auto;
    width: 24px;
    height: 24px;
    margin-right: 4px;
    border-radius: 7px;
  }

  .address-wrap {
    position: relative;
    display: flex;
    align-items: center;
    flex: 1;
    min-width: 220px;
    transition: flex-grow 0.18s ease;
  }

  .address-icon {
    position: absolute;
    left: 14px;
    color: #6f6f78;
    font-size: 15px;
    pointer-events: none;
  }

  #address {
    padding-left: 34px;
    padding-right: 40px;
  }

  .address-star {
    position: absolute;
    right: 4px;
    height: 26px;
    min-width: 26px;
    padding: 0;
    border: none;
    border-radius: 50%;
    background: transparent;
    color: #9a9aa3;
    font-size: 15px;
    cursor: pointer;
  }

  .address-star:hover:not(:disabled) {
    background: #26262c;
    color: #fff;
  }

  .address-star.on {
    color: #f5c542;
  }

  .address-wrap:focus-within {
    flex-grow: 2;
  }

  .bar input {
    flex: 1;
    height: 32px;
    padding: 0 14px;
    border: 1px solid #2a2a30;
    border-radius: 999px;
    background: #0f0f13;
    color: inherit;
    font: inherit;
    outline: none;
    transition: border-color 0.15s, box-shadow 0.15s;
  }

  .bar input:focus {
    border-color: #6b7fd4;
    box-shadow: 0 0 0 3px #5b8def26;
  }

  #hide-input {
    flex: 0 0 130px;
  }

  .bar button {
    height: 32px;
    min-width: 32px;
    padding: 0 10px;
    border: 1px solid transparent;
    border-radius: 8px;
    background: transparent;
    color: #9a9aa3;
    cursor: pointer;
    transition: background 0.15s, color 0.15s;
  }

  .bar button:hover:not(:disabled) {
    background: #26262c;
    color: #fff;
  }

  .bar button:disabled {
    opacity: 0.3;
    cursor: default;
  }

  .bar button.on {
    background: #26262c;
    color: #9da1f2;
  }

  .menu {
    flex: 1 0 100%;
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 16px 28px;
    max-height: 55vh;
    overflow-y: auto;
    padding: 14px 18px 16px;
    background: #17171b;
    border-bottom: 1px solid #222228;
    animation: menu-in 0.14s ease-out;
  }

  @keyframes menu-in {
    from {
      opacity: 0;
      transform: translateY(-4px);
    }
    to {
      opacity: 1;
      transform: none;
    }
  }

  .permission {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin: 8px 10px 0;
    padding: 8px 12px;
    background: #141417;
    border: 1px solid #5b8def;
    border-radius: 10px;
    box-shadow: 0 10px 30px #0008;
    font-size: 13px;
    animation: menu-in 0.14s ease-out;
  }

  .permission-site {
    font-weight: 600;
    color: #eef0ff;
  }

  .permission-actions {
    display: flex;
    gap: 6px;
    margin-left: auto;
  }

  .permission-actions button {
    padding: 4px 10px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    cursor: pointer;
  }

  .permission-actions button:first-child {
    border-color: #5b8def;
    color: #9da1f2;
  }

  .menu-row.shortcuts {
    gap: 12px;
    color: #77777f;
    font-size: 11px;
  }

  kbd {
    display: inline-block;
    margin-right: 2px;
    padding: 0 4px;
    border: 1px solid #2f2f36;
    border-radius: 4px;
    background: #101014;
    color: #9a9aa3;
    font-family: inherit;
    font-size: 10px;
    line-height: 16px;
  }

  .menu-section {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .menu-section h3 {
    margin: 0;
    font-size: 10px;
    font-weight: 600;
    letter-spacing: 0.1em;
    text-transform: uppercase;
    color: #6f6f78;
  }

  .menu-section .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }

  .menu-section label {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
    color: #9a9aa3;
  }

  .stat {
    margin: 0;
    font-size: 11px;
    color: #77777f;
  }

  .shortcuts {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    font-size: 11px;
    color: #77777f;
  }

  .menu input,
  .menu select {
    height: 28px;
    padding: 0 10px;
    border: 1px solid #2a2a30;
    border-radius: 999px;
    background: #101014;
    color: inherit;
    font: inherit;
    font-size: 12px;
    outline: none;
    transition: border-color 0.15s, box-shadow 0.15s;
  }

  .menu input:focus,
  .menu select:focus {
    border-color: #6b7fd4;
    box-shadow: 0 0 0 3px #5b8def26;
  }

  #hide-input {
    flex: 1;
    min-width: 140px;
  }

  #memory-budget {
    width: 64px;
  }

  .menu button {
    height: 28px;
    padding: 0 12px;
    border: 1px solid #2a2a30;
    border-radius: 999px;
    background: transparent;
    color: #c9c9d0;
    font: inherit;
    font-size: 12px;
    cursor: pointer;
    transition: background 0.15s, color 0.15s, border-color 0.15s;
  }

  .menu button:hover:not(:disabled) {
    background: #222228;
    color: #fff;
  }

  .menu button:disabled {
    opacity: 0.3;
    cursor: default;
  }

  .menu button.on {
    border-color: #5b8def;
    color: #9da1f2;
  }

  .extensions {
    padding: 8px 10px;
    background: #101014;
    border-bottom: 1px solid #2a2a30;
    font-size: 13px;
  }

  .extension {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 3px 0;
  }

  .extension button {
    padding: 3px 10px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    cursor: pointer;
  }

  #bookmark-page.on {
    color: #f5c542;
  }

  .suggestions {
    margin: 0;
    padding: 4px 10px 6px;
    list-style: none;
    background: #141417;
    border-bottom: 1px solid #222228;
    max-height: 320px;
    overflow-y: auto;
  }

  .suggestions button {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .suggestions button:hover,
  .suggestions button.selected {
    background: #26262c;
  }

  .suggestion-title,
  .suggestion-url {
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .suggestion-url {
    font-size: 12px;
    color: #8a8a93;
  }

  .panel {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 8px 10px;
    max-height: 40vh;
    background: #101014;
    border-bottom: 1px solid #2a2a30;
  }

  .panel-head {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .panel-title {
    font-weight: 600;
  }

  .panel-head input {
    flex: 1;
    padding: 6px 10px;
    border: 1px solid #2f2f36;
    border-radius: 8px;
    background: #1b1b1f;
    color: inherit;
    font: inherit;
    outline: none;
  }

  .panel-head input:focus {
    border-color: #5b8def;
  }

  .panel-head button {
    padding: 4px 10px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    cursor: pointer;
  }

  .panel-head button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .panel ul {
    margin: 0;
    padding: 0;
    list-style: none;
    overflow-y: auto;
  }

  .panel li {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  .entry {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
    gap: 2px;
    padding: 5px 8px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: inherit;
    text-align: left;
    cursor: pointer;
  }

  .entry:hover {
    background: #26262c;
  }

  .entry-title,
  .entry-url {
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .entry-url {
    font-size: 12px;
    color: #8a8a93;
  }

  .remove {
    padding: 2px 8px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    cursor: pointer;
  }

  .muted {
    padding: 6px 8px;
    color: #77777f;
  }

  .find {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px 8px;
    background: #161619;
    border-bottom: 1px solid #2a2a30;
  }

  .find input {
    flex: 1;
    padding: 6px 10px;
    border: 1px solid #2f2f36;
    border-radius: 8px;
    background: #101014;
    color: inherit;
    font: inherit;
    outline: none;
  }

  .find input:focus {
    border-color: #5b8def;
  }

  .find .count {
    min-width: 48px;
    text-align: right;
    font-size: 12px;
    color: #8a8a93;
  }

  .find button {
    padding: 4px 10px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    cursor: pointer;
  }

  .find button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .downloads {
    padding: 8px 10px;
    background: #101014;
    border-bottom: 1px solid #2a2a30;
    font-size: 13px;
  }

  .download {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 3px 0;
  }

  .download .file {
    flex: 0 1 240px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .download .state {
    flex: 0 0 70px;
    color: #8a8a93;
  }

  .download .path {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: #77777f;
    font-size: 12px;
  }

  .extension button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .install {
    display: flex;
    gap: 6px;
    padding-bottom: 4px;
  }

  .install input {
    flex: 1;
    padding: 5px 8px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #1b1b1f;
    color: inherit;
    font: inherit;
    outline: none;
  }

  .install input:focus {
    border-color: #5b8def;
  }

  .install button {
    padding: 3px 10px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    cursor: pointer;
  }

  .install button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .ext-text {
    display: flex;
    align-items: baseline;
    gap: 8px;
    min-width: 0;
  }

  .ext-id {
    overflow: hidden;
    color: #77777f;
    font-family: Consolas, monospace;
    font-size: 11px;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ext-actions {
    display: flex;
    flex-shrink: 0;
    gap: 6px;
  }

  .limits,
  .message {
    margin: 4px 0;
    color: #8a8a93;
    font-size: 12px;
  }

  .content {
    position: relative;
    flex: 1;
    min-height: 0;
  }

  .divider {
    position: absolute;
    background: transparent;
    z-index: 10;
    transition: background 0.12s;
  }

  .divider.vertical {
    top: 0;
    bottom: 0;
    width: 6px;
    cursor: col-resize;
  }

  .divider:not(.vertical) {
    left: 0;
    right: 0;
    height: 6px;
    cursor: row-resize;
  }

  .divider:hover,
  .divider:active {
    background: #5b8def66;
  }

  .drop-zone {
    position: absolute;
    z-index: 5;
    border: 2px dashed #5b8def;
    background: #5b8def22;
    pointer-events: none;
  }

  .drop-zone.left {
    inset: 0 auto 0 0;
    width: 30%;
  }

  .drop-zone.right {
    inset: 0 0 0 auto;
    width: 30%;
  }

  .drop-zone.top {
    inset: 0 0 auto 0;
    height: 30%;
  }

  .drop-zone.bottom {
    inset: auto 0 0 0;
    height: 30%;
  }

  .drop-zone.center {
    inset: 30%;
  }

  .context-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    padding: 8px 10px;
    background: #141417;
    border-bottom: 1px solid #222228;
    animation: menu-in 0.14s ease-out;
  }

  .context-tab {
    margin-right: 6px;
    color: #eef0ff;
    font-size: 12px;
    font-weight: 600;
  }

  .context-bar button {
    height: 26px;
    padding: 0 10px;
    border: 1px solid transparent;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }

  .context-bar button:hover {
    background: #31313a;
    color: #fff;
  }

  .context-done {
    margin-left: auto;
  }

  .switcher {
    display: flex;
    flex-direction: column;
    gap: 6px;
    max-height: 50vh;
    padding: 10px;
    background: #141417;
    border-bottom: 1px solid #222228;
    animation: menu-in 0.14s ease-out;
  }

  .switcher input {
    padding: 8px 10px;
    border: 1px solid #2f2f36;
    border-radius: 8px;
    background: #101014;
    color: inherit;
    font: inherit;
    outline: none;
  }

  .switcher input:focus {
    border-color: #5b8def;
  }

  .switcher ul {
    margin: 6px 0 0;
    padding: 0;
    list-style: none;
    overflow-y: auto;
  }

  .switcher li button {
    display: flex;
    align-items: baseline;
    gap: 10px;
    width: 100%;
    padding: 7px 9px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .switcher li button.selected {
    background: #26262c;
  }

  .switcher-title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .switcher-url {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: #77777f;
    font-size: 12px;
  }

  .empty {
    padding: 1rem;
    color: #77777f;
  }
</style>
