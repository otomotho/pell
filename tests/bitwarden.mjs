// Checks that the real Bitwarden extension loads and that its popup opens.
// Needs the Bitwarden Chrome build in the Extensions folder, and the app
// running with --remote-debugging-port=9222 (see AGENTS.md).
import { chromium } from "playwright-core";

const endpoint = process.env.CDP_ENDPOINT ?? "http://127.0.0.1:9222";
const CHROME_URL = "http://localhost:1420/";

const browser = await (async () => {
  const deadline = Date.now() + 300_000;
  while (Date.now() < deadline) {
    try {
      return await chromium.connectOverCDP(endpoint);
    } catch {
      await new Promise((r) => setTimeout(r, 500));
    }
  }
  throw new Error(`could not connect to CDP at ${endpoint}`);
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
  const chrome = await until(() => pages().find((p) => p.url() === CHROME_URL), "the chrome UI");
  if ((await chrome.locator(".extensions").count()) === 0) {
    await chrome.click("#extensions-toggle");
  }
  const row = await until(
    () => chrome.locator(".extension", { hasText: "Bitwarden Password Manager" }).first(),
    "Bitwarden in the extension list",
    10000,
  ).catch(async () => {
    // Fall back to showing what the list actually contains.
    const rows = await chrome.locator(".extension").allTextContents();
    throw new Error(`Bitwarden not listed; rows: ${JSON.stringify(rows)}`);
  });
  const popupButton = row.locator("button.popup");
  if (await popupButton.isDisabled()) throw new Error("Bitwarden popup button is disabled");
  await popupButton.click();

  const popup = await until(
    () =>
      pages().find(
        (p) => p.url().startsWith("chrome-extension://") && p.url().includes("/popup/"),
      ),
    "the Bitwarden popup",
    15000,
  );
  await popup.waitForLoadState("domcontentloaded");
  await popup.waitForTimeout(3000);
  const body = (await popup.locator("body").innerText()).slice(0, 400);
  const title = await popup.title();
  console.log(`PASS: Bitwarden popup opened (${popup.url()}) title=${title}`);
  console.log("--- popup text ---");
  console.log(body || "(empty)");
} finally {
  await browser.close();
}
