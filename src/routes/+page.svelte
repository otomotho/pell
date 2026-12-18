<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount, tick } from "svelte";

  type Tab = { id: number; url: string; title: string; loaded: boolean };
  type TabInfo = { id: number; url: string; title: string };
  type Rect = { x: number; y: number; width: number; height: number };
  type Session = { tabs: string[]; active: number | null };
  type ExtensionEntry = {
    folder: string;
    name: string;
    id: string | null;
    popup: string | null;
  };
  type Pane = { id: number; rect: Rect };
  type NewWindowRequest = { tab: number; url: string };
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
    if (findOpen) closeFind();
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
    if (findOpen && id !== activeId) closeFind();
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
    if (findOpen && id === activeId) closeFind();
    const closing = tabs.find((t) => t.id === id);
    if (closing) {
      closedStack.push(closing.url);
      if (closedStack.length > 10) closedStack.shift();
    }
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

  async function go(event: Event) {
    event.preventDefault();
    const input = address.trim();
    if (!input) return;
    if (activeId === null) {
      await openTab(input);
      return;
    }
    const tab = tabs.find((t) => t.id === activeId);
    if (tab) {
      tab.url = input;
      tab.loaded = true;
    }
    await invoke("navigate_tab", { id: activeId, input });
    scheduleSave();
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

  function focusAddress() {
    addressInput?.focus();
    addressInput?.select();
  }

  async function newTab() {
    await openTab("about:blank");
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
    else if (event.shiftKey && key === "tab") void cycleTab(-1);
    else if (key === "tab") void cycleTab(1);
    else if (key === "t") void newTab();
    else if (key === "w") void closeActive();
    else if (key === "l") focusAddress();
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
      scheduleSave();
    });
    const stopAdUpdates = listen<number>("ad-blocked", () => {
      blocked += 1;
    });
    // target=_blank / window.open from a page: the engine denied the OS
    // window, the chrome opens a tab instead.
    const stopNewWindows = listen<NewWindowRequest>("new-window", (event) => {
      openTab(event.payload.url).catch(console.error);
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

    return () => {
      observer.disconnect();
      window.removeEventListener("resize", syncBounds);
      window.removeEventListener("keydown", onKeydown);
      stopTabUpdates.then((unlisten) => unlisten());
      stopAdUpdates.then((unlisten) => unlisten());
      stopNewWindows.then((unlisten) => unlisten());
      stopFindResults.then((unlisten) => unlisten());
      stopDownloads.then((unlisten) => unlisten());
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
        <input
          id="address"
          bind:this={addressInput}
          bind:value={address}
          placeholder="Address or search"
          spellcheck="false"
          onkeydown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              go(e);
            }
          }}
        />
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
        <button id="downloads-toggle" type="button" onclick={() => (showDownloads = !showDownloads)} title="Downloads">
          Downloads{downloads.length > 0 ? ` (${downloads.length})` : ""}
        </button>
      </form>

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

      <div class="status">
        <span id="blocked">Ads blocked: {blocked}</span>
        {#if extraIds.length > 0}<span id="panes">{visibleIds().length} panes</span>{/if}
      </div>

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
    gap: 6px;
    padding: 6px 8px;
    background: #1b1b1f;
    border-bottom: 1px solid #2a2a30;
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
    padding: 3px 10px;
    font-size: 12px;
    color: #8a8a93;
    background: #161619;
    border-bottom: 1px solid #2a2a30;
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
