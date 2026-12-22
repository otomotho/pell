// End-to-end smoke test over CDP.
//
// Launch the app with a debugging port, then run this:
//   $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=9222"
//   pnpm tauri dev
//   pnpm test:smoke
//
// It drives the real chrome UI (Svelte) and checks the content tab
// through its own CDP target: tab creation, navigation and the
// hide-selector stylesheet.
import { chromium } from "playwright-core";
import { readFileSync } from "node:fs";

const endpoint = process.env.CDP_ENDPOINT ?? "http://127.0.0.1:9222";
const CHROME_URL = "http://localhost:1420/";
const FIXTURE = "http://localhost:1420/fixture.html";

const browser = await (async () => {
  // The first debug build in CI can take several minutes.
  const deadline = Date.now() + 600_000;
  let lastError;
  while (Date.now() < deadline) {
    try {
      return await chromium.connectOverCDP(endpoint);
    } catch (error) {
      lastError = error;
      await new Promise((r) => setTimeout(r, 500));
    }
  }
  throw new Error(`could not connect to CDP at ${endpoint}: ${lastError}`);
})();
const pages = () => browser.contexts().flatMap((c) => c.pages());

async function until(check, what, timeout = 30000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const value = await check();
    if (value) return value;
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error(
    `timed out waiting for ${what}; open pages: ${pages().map((p) => p.url()).join(", ")}`,
  );
}

try {
  const chrome = await until(
    () => pages().find((p) => p.url() === CHROME_URL),
    "the chrome UI",
  );

  // The settings menu is a webview over the page: openMenu returns its page,
  // on the actions view; openSettings opens it on the settings view.
  async function openMenu() {
    let panel = pages().find((p) => p.url().endsWith("/menu.html"));
    if (!panel) {
      await chrome.click("#menu-toggle");
      const deadline = Date.now() + 10_000;
      while (!panel && Date.now() < deadline) {
        panel = pages().find((p) => p.url().endsWith("/menu.html"));
        if (!panel) await new Promise((r) => setTimeout(r, 200));
      }
    }
    if (!panel) throw new Error("the menu panel did not open");
    if (await panel.locator("#settings-view").isVisible()) await panel.click("#back-to-menu");
    return panel;
  }
  async function openSettings() {
    const panel = await openMenu();
    if (await panel.locator("#settings-view").isHidden()) await panel.click("#open-settings");
    return panel;
  }
  await (await openSettings()).selectOption("#sleep-after", "0");

  // One tab opens at launch; a second one comes from the + button.
  await until(
    () => pages().find((p) => p.url().endsWith("/start.html")),
    "the first tab",
    90_000,
  ).catch(async (error) => {
    const text = await chrome.evaluate(() => document.body.innerText.slice(0, 300));
    throw new Error(`${error.message}; chrome shows: ${text}`);
  });
  await chrome.click("#new-tab");
  await until(async () => {
    const blanks = pages().filter((p) => p.url().endsWith("/start.html"));
    return blanks.length >= 2 ? blanks[blanks.length - 1] : null;
  }, "a second tab");
  console.log("PASS: two tabs open");

  // Navigate the active (second) tab through the address bar.
  // Unique URLs: with several fixture pages open, a URL is the only reliable id.
  const first = `${FIXTURE}?first=${Date.now()}`;
  await chrome.fill("#address", first);
  await chrome.press("#address", "Enter");
  let page = await until(
    () => pages().find((p) => p.url() === first),
    "the fixture page",
    15000,
  );
  await page.waitForLoadState("domcontentloaded");
  const h1 = await page.evaluate(() => {
    const el = document.querySelector("h1");
    return el ? getComputedStyle(el).display : null;
  });
  if (h1 !== "block") throw new Error(`h1 should be visible, display=${h1}`);
  console.log("PASS: tab navigated to the fixture page");

  // Back and forward go through the engine's history.
  const second = `${first}&second=1`;
  await chrome.fill("#address", second);
  await chrome.press("#address", "Enter");
  await until(() => pages().some((p) => p.url() === second), "the second fixture page", 10000);
  // Give WebView2 a moment to commit the history entry.
  await new Promise((r) => setTimeout(r, 800));
  await chrome.click("#back");
  await until(() => pages().some((p) => p.url() === first), "back to the first page", 10000);
  await chrome.click("#forward");
  await until(() => pages().some((p) => p.url() === second), "forward to the second page", 10000);
  await chrome.click("#back");
  page = await until(
    () => pages().find((p) => p.url() === first),
    "back to the fixture again",
    10000,
  );
  await page.waitForLoadState("domcontentloaded");
  console.log("PASS: back and forward work");

  // The fixture loads an image from a blocklisted host: it must never leave.
  await until(
    async () =>
      (await openSettings())
        .locator("#blocked")
        .evaluate((el) => /[1-9]\d* ads blocked/i.test(el.textContent ?? "")),
    "the ad blocker to count a blocked request",
    10000,
  );
  console.log("PASS: a request to a blocklisted host is refused");

  // The test extension's content script ran in the page.
  const marker = await until(
    () => page.evaluate(() => document.documentElement.dataset.testExtension ?? null),
    "the test extension content script",
    10000,
  );
  if (marker !== "1") throw new Error(`unexpected content script marker: ${marker}`);
  console.log("PASS: extension content script runs in the page");

  // Hide a selector from the chrome and check the page really lost it.
  const hidePanel = await openMenu();
  await hidePanel.fill("#hide-input", "h1");
  await hidePanel.click("#hide-button");
  const hidden = await until(
    () =>
      page.evaluate(() => {
        const el = document.querySelector("h1");
        return el && getComputedStyle(el).display === "none";
      }),
    "the h1 to be hidden",
    10000,
  );
  if (!hidden) throw new Error("hide selector did not apply");
  console.log("PASS: hide selector injected into the page");

  // A reload re-injects the hidden selectors on the new document.
  await chrome.click("#reload");
  await until(
    () =>
      page
        .evaluate(() => {
          const el = document.querySelector("h1");
          return el && getComputedStyle(el).display === "none";
        })
        .catch(() => false),
    "the h1 to stay hidden after a reload",
    15000,
  );
  console.log("PASS: hidden selectors survive a reload");

  // The other tab is a different document: hiding must be per tab.
  const other = pages().find((p) => p.url().endsWith("/start.html"));
  if (!other) throw new Error("the blank tab disappeared");
  const otherH1 = await other.evaluate(() => document.querySelector("h1") !== null);
  if (otherH1) throw new Error("blank tab unexpectedly shows the fixture");
  console.log("PASS: tabs are separate documents");

  // Sleep the page, then come back to it: WebView2 must resume it intact.
  await (await openMenu()).click("#sleep");
  await chrome.locator(".tab .title").nth(0).click();
  await chrome.locator(".tab .title").nth(1).click();
  const alive = await Promise.race([
    page.evaluate(() => document.title),
    new Promise((_, reject) => setTimeout(() => reject(new Error("the suspended tab never came back")), 15000)),
  ]);
  if (alive !== "Fixture") throw new Error(`expected the fixture after resume, got ${alive}`);
  console.log("PASS: a sleeping tab resumes");

  // Tabs can live on the side, and the pages follow the new content area.
  // Start from the strip on top, whatever the saved preference is.
  if ((await chrome.locator("aside.side").count()) > 0) {
    await (await openMenu()).click("#sidebar");
    await new Promise((r) => setTimeout(r, 300));
  }
  const layoutBefore = await chrome.evaluate(() =>
    window.__TAURI_INTERNALS__.invoke("tab_layout"),
  );
  const activeBefore = layoutBefore.find((t) => t.visible);
  await (await openMenu()).click("#sidebar");
  await until(
    async () => {
      const layout = await chrome.evaluate(() =>
        window.__TAURI_INTERNALS__.invoke("tab_layout"),
      );
      const active = layout.find((t) => t.id === activeBefore.id);
      return active && active.rect.width < activeBefore.rect.width;
    },
    "the page to follow the side panel",
    10000,
  );
  const sideTabs = await chrome.locator("aside.side .tab").count();
  if (sideTabs < 2) throw new Error(`expected tabs in the side panel, found ${sideTabs}`);
  console.log("PASS: tabs move to the side panel");
  await (await openMenu()).click("#sidebar");

  // Split view: up to four pages, with a draggable divider.
  await chrome.click("#new-tab");
  await chrome.click("#new-tab");
  await until(async () => (await chrome.locator(".tab").count()) === 4, "four tabs");

  const visiblePanes = async () =>
    (
      await chrome.evaluate(() => window.__TAURI_INTERNALS__.invoke("tab_layout"))
    ).filter((t) => t.visible);

  await (await openMenu()).click("#split");
  await until(async () => (await visiblePanes()).length === 2, "two panes");
  await (await openMenu()).click("#add-pane");
  await until(async () => (await visiblePanes()).length === 3, "three panes");
  await (await openMenu()).click("#add-pane");
  const four = await until(async () => {
    const panes = await visiblePanes();
    return panes.length === 4 ? panes : null;
  }, "four panes");
  const xs = four.map((t) => t.rect.x).sort((a, b) => a - b);
  if (new Set(xs).size !== 4) throw new Error("panes overlap");
  console.log("PASS: four panes side by side");

  const widthsBefore = four.map((t) => t.rect.width);
  const divider = chrome.locator(".divider").first();
  const box = await divider.boundingBox();
  await chrome.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await chrome.mouse.down();
  await chrome.mouse.move(box.x + box.width / 2 + 100, box.y + box.height / 2, { steps: 8 });
  await chrome.mouse.up();
  await until(async () => {
    const panes = await visiblePanes();
    return panes.some((p, i) => Math.abs(p.rect.width - widthsBefore[i]) > 20);
  }, "the divider to resize the panes");
  console.log("PASS: the divider resizes the panes");

  await (await openMenu()).click("#split");
  await until(async () => (await visiblePanes()).length === 1, "split view to close");

  // The extension popup opens as its own extension page.
  await (await openMenu()).click("#extensions-toggle");
  await chrome.click('button.popup[data-name="test-extension"]');
  const popup = await until(
    () =>
      pages().find(
        (p) => p.url().startsWith("chrome-extension://") && p.url().endsWith("/popup.html"),
      ),
    "the extension popup",
    15000,
  );
  const heading = await popup.locator("#test-popup").textContent();
  if (heading !== "Test popup") throw new Error(`unexpected popup content: ${heading}`);
  await chrome.click("button.popup[data-name=test-extension]");
  console.log("PASS: the extension popup opens");

  // Ctrl+K switches tabs from the keyboard.
  await chrome.keyboard.press("Control+k");
  await chrome.fill("#switcher-input", "fixture");
  await chrome.press("#switcher-input", "Enter");
  await until(
    async () => (await chrome.locator("#address").inputValue()).includes("fixture"),
    "the switcher to activate a tab",
    15000,
  );
  console.log("PASS: Ctrl+K switches tabs");

  // The session is written for the next launch.
  const sessionFile = `${process.env.APPDATA}\\app.pell.browser\\session.json`;
  const saved = await until(
    () => {
      try {
        return JSON.parse(readFileSync(sessionFile, "utf8"));
      } catch {
        return null;
      }
    },
    "the session file",
    5000,
  );
  if (!saved.tabs.some((url) => url.startsWith(FIXTURE))) {
    throw new Error(`session does not list ${FIXTURE}: ${JSON.stringify(saved)}`);
  }
  console.log("PASS: the session is saved");

  // Idle background tabs unload, and a click brings them back.
  const sleepPanel = await openSettings();
  if (await sleepPanel.locator("#keep-site").evaluate((el) => el.classList.contains("on"))) {
    await sleepPanel.click("#keep-site");
  }
  const previousSleep = await sleepPanel.locator("#sleep-after").inputValue();
  await sleepPanel.selectOption("#sleep-after", "10");
  await until(
    async () => (await chrome.locator(".tab.sleeping").count()) > 0,
    "an idle tab to sleep",
    60000,
  );
  // Stop the policy so no other tab sleeps while we watch this one wake.
  await (await openSettings()).selectOption("#sleep-after", "0");
  const sleepingBefore = await chrome.locator(".tab.sleeping").count();
  await chrome.locator(".tab.sleeping .title").first().click();
  await until(
    async () => (await chrome.locator(".tab.sleeping").count()) === sleepingBefore - 1,
    "the sleeping tab to wake",
    30000,
  );
  await (await openSettings()).selectOption("#sleep-after", previousSleep);
  console.log("PASS: idle tabs sleep and wake on click");

  // Middle click closes a tab.
  const tabsBefore = await chrome.locator(".tab").count();
  await chrome.click("#new-tab");
  await until(
    async () => (await chrome.locator(".tab").count()) === tabsBefore + 1,
    "the new tab",
    10000,
  );
  await chrome.locator(".tab").last().click({ button: "middle" });
  await until(
    async () => (await chrome.locator(".tab").count()) === tabsBefore,
    "the middle-clicked tab to close",
    10000,
  );
  console.log("PASS: middle click closes a tab");
} finally {
  await browser.close();
}


