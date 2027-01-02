// Run with Playwright and Chromium. All HTTP is intercepted on loopback.
const assert = require("node:assert/strict");
const path = require("node:path");
const { chromium } = require("playwright-core");

(async () => {
  const browser = await chromium.launch({ channel: process.env.CHROME_CHANNEL || undefined });
  try {
    for (const enabled of [false, true]) {
      const page = await browser.newPage();
      const requests = [];
      await page.route("**/*", route => {
        const url = new URL(route.request().url());
        if (url.hostname !== "127.0.0.1") return route.abort();
        if (url.pathname === "/") return route.fulfill({ contentType: "text/html", body: "<div id='pet'></div>" });
        if (/^\/assets\/[\w-]+\.js$/.test(url.pathname)) {
          return route.fulfill({ path: path.join(__dirname, "..", url.pathname) });
        }
        requests.push(route.request().postDataJSON());
        return route.fulfill({ json: {
          greeting: "Hello", conversation: "thread", reply: { text: "OK", offer_ticket: true },
          watch: enabled ? { chat: "chat" + requests.length, ticket: "ticket" + requests.length } : undefined,
        } });
      });
      await page.goto("http://127.0.0.1/");
      await page.evaluate(async () => {
        const { SupportChat } = await import("/assets/support.js");
        const { Api } = await import("/assets/api.js");
        const chat = new SupportChat(document.querySelector("#pet"), { api: new Api(location.origin) });
        chat.build();
        await chat.open();
      });
      const traps = page.locator('[name="entry_marker"]');
      assert.equal(await traps.count(), enabled ? 2 : 0);
      if (enabled) {
        for (const field of await traps.all()) {
          assert.equal(await field.evaluate(el => {
            el.focus();
            return el.hidden && el.inert && el.tabIndex === -1 && el.autocomplete === "off" &&
              el.getAttribute("aria-hidden") === "true" && document.activeElement !== el && !el.value;
          }), true);
        }
        await page.locator(".chat-form [name=entry_marker]").evaluate(el => el.value = "private@example.invalid");
      }
      await page.fill("[name=message]", "Private question");
      await page.press("[name=message]", "Enter");
      await page.locator("[name=email]").waitFor();
      // Drive Chrome's native address autofill with a disposable profile.
      const cdp = await page.context().newCDPSession(page);
      await cdp.send("Autofill.enable");
      const { root } = await cdp.send("DOM.getDocument");
      const { nodeId } = await cdp.send("DOM.querySelector", { nodeId: root.nodeId, selector: "[name=email]" });
      const { node } = await cdp.send("DOM.describeNode", { nodeId });
      await page.focus("[name=email]");
      await cdp.send("Autofill.trigger", {
        fieldId: node.backendNodeId,
        address: { fields: [{ name: "EMAIL_ADDRESS", value: "reply@example.invalid" }] },
      });
      await page.waitForFunction(() => document.querySelector("[name=email]").value === "reply@example.invalid", null, { timeout: 3000 });
      assert.deepEqual(await traps.evaluateAll(fields => fields.map(field => field.value)), enabled ? ["", ""] : []);
      await page.press("[name=email]", "Enter");
      await page.waitForFunction(() => !document.querySelector("#pet").support.busy);
      assert.deepEqual(requests.slice(1), [
        { conversation: null, warden: "ram", message: "Private question", topic: null,
          ...(enabled && { watch: { token: "chat1", filled: true } }) },
        { conversation: "thread", email: "reply@example.invalid",
          ...(enabled && { watch: { token: "ticket2", filled: false } }) },
      ]);
      await page.close();
    }
    console.log("Support forms passed with watching off and on");
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
