<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { relaunch } from "@tauri-apps/plugin-process";
  import { check, type Update } from "@tauri-apps/plugin-updater";
  import { onMount } from "svelte";

  type Tab = { id: number; url: string; title: string; loaded: boolean };
  type TabInfo = { id: number; url: string; title: string; finished: boolean };
  type HistoryEntry = { url: string; title: string; at: number };
  type Rect = { x: number; y: number; width: number; height: number };
  type Session = { tabs: string[]; active: number | null };
  type ExtensionEntry = {
    folder: string;
    name: string;
    id: string | null;
    popup: string | null;
  };
  type Pane = { id: number; rect: Rect };

  const GAP = 6; // pixels left between panes for the divider
  const MIN_RATIO = 0.15;

  let tabs: Tab[] = $state([]);
  let activeId: number | null = $state(null);
  let address = $state("");
  let hideSelector = $state("");
  let blocked = $state(0);
  let host: HTMLDivElement;

  let sidebar = $state(false);

  // Split view: the active page plus up to three more, with their widths.
  let extraIds: number[] = $state([]);
  let ratios: number[] = $state([]);

  let showExtensions = $state(false);
  let extensionEntries: ExtensionEntry[] = $state([]);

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

  let hostRect: Rect = $state({ x: 0, y: 0, width: 0, height: 0 });

  function measure() {
    const r = host.getBoundingClientRect();
    hostRect = { x: r.x, y: r.y, width: r.width, height: r.height };
  }

  function contentRect(): Rect {
    return hostRect;
  }

  function visibleIds(): number[] {
    return activeId === null ? [] : [activeId, ...extraIds];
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

  function layoutModel(): { panes: Pane[]; dividers: number[] } {
    const ids = visibleIds();
    if (ids.length === 0) return { panes: [], dividers: [] };
    const r = hostRect;
    if (ids.length === 1) return { panes: [{ id: ids[0], rect: r }], dividers: [] };
    const total = r.width - GAP * (ids.length - 1);
    const paneWidths = widths(total, ids.length);
    const panes: Pane[] = [];
    const dividers: number[] = [];
    let x = r.x;
    ids.forEach((id, i) => {
      panes.push({
        id,
        rect: {
          x: Math.round(x),
          y: r.y,
          width: Math.max(1, Math.round(paneWidths[i])),
          height: r.height,
        },
      });
      x += paneWidths[i];
      if (i < ids.length - 1) {
        dividers.push(x);
        x += GAP;
      }
    });
    return { panes, dividers };
  }

  const model = $derived(layoutModel());

  async function applyLayout() {
    if (activeId === null) return;
    await invoke("apply_layout", { entries: model.panes });
  }

  function syncBounds() {
    measure();
    applyLayout().catch(console.error);
  }

  let saveTimer: ReturnType<typeof setTimeout> | undefined;
  function scheduleSave() {
    clearTimeout(saveTimer);
    saveTimer = setTimeout(() => {
      const active = tabs.findIndex((t) => t.id === activeId);
      const session: Session = { tabs: tabs.map((t) => t.url), active: active >= 0 ? active : null };
      invoke("save_session", { session }).catch(console.error);
    }, 400);
  }

  async function openTab(input = "about:blank", lazy = false) {
    const info = await invoke<TabInfo>("open_tab", {
      input: lazy ? "about:blank" : input,
      rect: contentRect(),
    });
    tabs.push({ ...info, url: input, loaded: !lazy });
    activeId = info.id;
    extraIds = [];
    ratios = [];
    address = input;
    scheduleSave();
  }

  async function activate(id: number) {
    const tab = tabs.find((t) => t.id === id);
    if (!tab) return;
    if (extraIds.includes(id) || id !== activeId) {
      extraIds = [];
      ratios = [];
    }
    activeId = id;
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
    await invoke("close_tab", { id });
    tabs = tabs.filter((t) => t.id !== id);
    if (extraIds.includes(id)) {
      extraIds = extraIds.filter((other) => other !== id);
      ratios = equalRatios(extraIds.length + 1);
    }
    if (activeId === id) {
      activeId = null;
      if (tabs.length > 0) await activate(tabs[tabs.length - 1].id);
    }
    await applyLayout();
    scheduleSave();
  }

  async function toggleSplit() {
    if (activeId === null) return;
    if (extraIds.length > 0) {
      extraIds = [];
      ratios = [];
    } else {
      const other = tabs.find((t) => t.id !== activeId);
      if (!other) return;
      extraIds = [other.id];
      ratios = equalRatios(2);
    }
    await invoke("activate_tab", { id: activeId, rect: contentRect() });
    await applyLayout();
  }

  async function addPane() {
    if (activeId === null || extraIds.length >= 3) return;
    const next = tabs.find((t) => t.id !== activeId && !extraIds.includes(t.id));
    if (!next) return;
    const count = extraIds.length + 1;
    const kept = ratios.length === count ? ratios.map((ratio) => (ratio * count) / (count + 1)) : [];
    extraIds = [...extraIds, next.id];
    ratios = [...(kept.length === count ? kept : equalRatios(count + 1)), 1 / (count + 1)];
    await applyLayout();
  }

  let drag: { index: number; startX: number; startRatios: number[] } | null = null;

  function startDrag(event: PointerEvent, index: number) {
    drag = { index, startX: event.clientX, startRatios: [...ratios] };
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  }

  function moveDrag(event: PointerEvent) {
    if (!drag) return;
    const count = visibleIds().length;
    if (count < 2) return;
    const total = hostRect.width - GAP * (count - 1);
    const delta = (event.clientX - drag.startX) / total;
    const next = [...drag.startRatios];
    const left = next[drag.index] + delta;
    const right = next[drag.index + 1] - delta;
    if (left < MIN_RATIO || right < MIN_RATIO) return;
    next[drag.index] = left;
    next[drag.index + 1] = right;
    ratios = next;
    applyLayout().catch(console.error);
  }

  function endDrag() {
    drag = null;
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

  async function toggleExtensions() {
    showExtensions = !showExtensions;
    if (!showExtensions) return;
    extensionEntries = await invoke<ExtensionEntry[]>("extension_entries");
  }

  async function openPopup(entry: ExtensionEntry) {
    if (!entry.id || !entry.popup) return;
    await openTab(`chrome-extension://${entry.id}/${entry.popup}`);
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
        updateMessage = "Search is up to date.";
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

  function onKeydown(event: KeyboardEvent) {
    if (!(event.ctrlKey || event.metaKey)) return;
    if (event.shiftKey && event.key.toLowerCase() === "b") {
      event.preventDefault();
      toggleBookmarks().catch(console.error);
    } else if (!event.shiftKey && event.key.toLowerCase() === "y") {
      event.preventDefault();
      toggleHistory().catch(console.error);
    }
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

  async function restoreSession() {
    const session = await invoke<Session | null>("load_session");
    if (!session || session.tabs.length === 0) {
      await openTab();
      return;
    }
    for (const url of session.tabs) {
      await openTab(url, true);
    }
    const index = Math.min(session.active ?? 0, tabs.length - 1);
    await activate(tabs[index].id);
  }

  onMount(() => {
    measure();
    restoreSession().catch(console.error);
    invoke<number>("blocked_count").then((count) => (blocked = count)).catch(console.error);

    const observer = new ResizeObserver(syncBounds);
    observer.observe(host);
    window.addEventListener("resize", syncBounds);
    window.addEventListener("keydown", onKeydown);

    const stopTabUpdates = listen<TabInfo>("tab-updated", (event) => {
      tabs = tabs.map((t) =>
        t.id === event.payload.id
          ? { ...t, title: event.payload.title, url: t.loaded ? event.payload.url : t.url }
          : t,
      );
      if (activeId === event.payload.id) address = event.payload.url;
      // Only a finished page load is a visit: `tab-updated` fires on start too.
      if (event.payload.finished && /^https?:/.test(event.payload.url)) {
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

    return () => {
      observer.disconnect();
      window.removeEventListener("resize", syncBounds);
      window.removeEventListener("keydown", onKeydown);
      stopTabUpdates.then((unlisten) => unlisten());
      stopAdUpdates.then((unlisten) => unlisten());
    };
  });
</script>

{#snippet tabList()}
  {#each tabs as tab (tab.id)}
    <button
      class="tab"
      class:active={tab.id === activeId}
      class:split={extraIds.includes(tab.id)}
      onclick={() => activate(tab.id)}
      title={tab.url}
    >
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
  {/each}
  <button id="new-tab" class="new" onclick={() => openTab()} title="New tab">+</button>
{/snippet}

<div class="shell">
  {#if !sidebar}
    <nav class="tabs">{@render tabList()}</nav>
  {/if}

  <div class="middle">
    {#if sidebar}
      <aside class="side">{@render tabList()}</aside>
    {/if}

    <div class="main">
      <form class="bar" onsubmit={go}>
        <button id="back" type="button" onclick={back} disabled={activeId === null} title="Back">←</button>
        <button id="forward" type="button" onclick={forward} disabled={activeId === null} title="Forward">→</button>
        <button id="reload" type="button" onclick={reload} disabled={activeId === null} title="Reload">⟳</button>
        <div class="address-wrap">
          <input
            id="address"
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
        </div>
        <input
          id="hide-input"
          bind:value={hideSelector}
          placeholder="Hide selector…"
          spellcheck="false"
          onkeydown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              hide(e);
            }
          }}
        />
        <button id="hide-button" type="button" onclick={hide} disabled={activeId === null}>Hide</button>
        <button id="sleep" type="button" onclick={sleep} disabled={activeId === null} title="Put the tab to sleep">Sleep</button>
        <button id="split" type="button" onclick={toggleSplit} disabled={activeId === null || tabs.length < 2} title="Split view">▥</button>
        <button id="add-pane" type="button" onclick={addPane} disabled={extraIds.length === 0 || extraIds.length >= 3} title="Add a pane">＋</button>
        <button id="sidebar" type="button" onclick={() => (sidebar = !sidebar)} title="Tabs on the side">▤</button>
        <button id="extensions-toggle" type="button" onclick={toggleExtensions} title="Extensions">Ext</button>
        <button
          id="bookmark-page"
          type="button"
          class:on={currentBookmarked}
          onclick={bookmarkCurrent}
          disabled={activeId === null}
          title="Bookmark this page"
        >{currentBookmarked ? "★" : "☆"}</button>
        <button id="history-toggle" type="button" onclick={toggleHistory} title="History (Ctrl+Y)">History</button>
        <button id="bookmarks-toggle" type="button" onclick={toggleBookmarks} title="Bookmarks (Ctrl+Shift+B)">Bookmarks</button>
      </form>

      <div class="status">
        <span id="blocked">Ads blocked: {blocked}</span>
        <span class="status-right">
          {#if extraIds.length > 0}<span id="panes">{visibleIds().length} panes</span>{/if}
          {#if updateMessage}<span id="update-status">{updateMessage}</span>{/if}
          {#if pendingUpdate}
            <button
              id="install-update"
              type="button"
              onclick={installUpdate}
              disabled={updateChecking}
            >
              Install &amp; restart
            </button>
          {/if}
          <button
            id="check-updates"
            type="button"
            onclick={checkUpdates}
            disabled={updateChecking}
          >
            Check for updates
          </button>
        </span>
      </div>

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
          {#each extensionEntries as entry (entry.folder)}
            <div class="extension">
              <span>{entry.name}{entry.id ? "" : " (not loaded)"}</span>
              <button
                class="popup"
                data-name={entry.folder}
                disabled={!entry.id || !entry.popup}
                onclick={() => openPopup(entry)}
              >
                Popup
              </button>
            </div>
          {:else}
            <p>No extension in the Extensions folder.</p>
          {/each}
        </section>
      {/if}

      <div class="content" bind:this={host}>
        {#each model.dividers as divider, index (index)}
          <div
            class="divider"
            style:left="{divider - hostRect.x - GAP / 2}px"
            onpointerdown={(e) => startDrag(e, index)}
            onpointermove={moveDrag}
            onpointerup={endDrag}
            role="separator"
            aria-orientation="vertical"
          ></div>
        {/each}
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
    align-items: stretch;
    gap: 2px;
    padding: 4px 4px 0;
    background: #141417;
    overflow-x: auto;
  }

  .side {
    display: flex;
    flex-direction: column;
    gap: 2px;
    width: 220px;
    padding: 6px;
    background: #141417;
    border-right: 1px solid #2a2a30;
    overflow-y: auto;
  }

  .tab {
    display: flex;
    align-items: center;
    gap: 6px;
    max-width: 220px;
    padding: 6px 10px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: #b9b9c0;
    cursor: pointer;
    font: inherit;
    text-align: left;
  }

  .tab.active {
    background: #1b1b1f;
    color: #fff;
  }

  .tab.split {
    outline: 1px dashed #5b8def;
  }

  .title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .close {
    padding: 0 4px;
    border-radius: 4px;
  }

  .close:hover {
    background: #333338;
  }

  .new {
    padding: 0 10px;
    border: none;
    background: transparent;
    color: #b9b9c0;
    font-size: 16px;
    cursor: pointer;
  }

  .bar {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding: 6px 8px;
    background: #1b1b1f;
    border-bottom: 1px solid #2a2a30;
  }

  .address-wrap {
    position: relative;
    display: flex;
    flex: 1;
    min-width: 180px;
  }

  .bar input {
    flex: 1;
    padding: 7px 10px;
    border: 1px solid #2f2f36;
    border-radius: 8px;
    background: #101014;
    color: inherit;
    font: inherit;
    outline: none;
  }

  .bar input:focus {
    border-color: #5b8def;
  }

  #hide-input {
    flex: 0 0 150px;
  }

  .bar button {
    padding: 7px 12px;
    border: 1px solid #2f2f36;
    border-radius: 8px;
    background: #26262c;
    color: inherit;
    cursor: pointer;
  }

  .bar button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .status {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 3px 10px;
    font-size: 12px;
    color: #8a8a93;
    background: #161619;
    border-bottom: 1px solid #2a2a30;
  }

  .status-right {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .status-right button {
    padding: 2px 8px;
    border: 1px solid #2f2f36;
    border-radius: 6px;
    background: #26262c;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }

  .status-right button:disabled {
    opacity: 0.4;
    cursor: default;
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
    position: absolute;
    top: 100%;
    left: 0;
    right: 0;
    z-index: 20;
    margin: 4px 0 0;
    padding: 4px;
    list-style: none;
    background: #101014;
    border: 1px solid #2f2f36;
    border-radius: 8px;
    box-shadow: 0 8px 24px #0008;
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

  .content {
    position: relative;
    flex: 1;
    min-height: 0;
  }

  .divider {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 6px;
    cursor: col-resize;
    background: transparent;
    z-index: 10;
  }

  .divider:hover,
  .divider:active {
    background: #5b8def66;
  }

  .empty {
    padding: 1rem;
    color: #77777f;
  }
</style>
