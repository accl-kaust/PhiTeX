// A real browser against a real `phitex watch`, for what a user clicks: one
// headless Chromium over the DevTools protocol, no packages (node's own
// WebSocket and fetch, as scripts/readme-capture.mjs). Clicks are the browser's
// (Input.dispatchMouseEvent at the element's centre), so a control under an
// overlay, hidden, or off screen fails as it does for a person.
//
//   PHITEX_BIN=path/to/phitex node --test viewer/browser/*.test.mjs
//
// PHITEX_VIEWER_JS=path serves that bundle instead of the binary's own (only
// to iterate on the viewer without a rebuild; the gate never sets it).
// CHROMIUM names the browser (default: chromium, else google-chrome).
// PHITEX_VIEWER_SHARD=K/N runs a file's K-th test of every N (the gate's
// viewer jobs, .github/workflows/frontends.yml: the suite's 45 tests, about
// 19 minutes one after another, on three runners), the others skipped.
import { test as nodeTest } from "node:test";
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// node:test's test, the file's tests dealt in turn to PHITEX_VIEWER_SHARD's K of N.
// Another shard's test is made skipped, not left out: a file with no test
// runs its before hooks (the browser started) but never its after hooks, and
// the browser kept it running until the job's time limit (colours.test.mjs,
// one test, in the shards but the first)
const shard = /^(\d+)\/(\d+)$/.exec(process.env.PHITEX_VIEWER_SHARD ?? "");
if (process.env.PHITEX_VIEWER_SHARD && (!shard || +shard[1] >= +shard[2])) throw new Error(`PHITEX_VIEWER_SHARD=${process.env.PHITEX_VIEWER_SHARD}: not K/N with K < N`);
let nth = 0;
export function test(...args) {
  const i = nth++;
  if (shard && i % +shard[2] !== +shard[1]) return nodeTest(args[0], { skip: `PHITEX_VIEWER_SHARD=${shard[0]}: shard ${i % +shard[2]}'s` }, () => {});
  return nodeTest(...args);
}

export function project(files) {
  const dir = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-browser-"));
  for (const [f, t] of Object.entries(files)) {
    mkdirSync(join(dir, f, ".."), { recursive: true });
    writeFileSync(join(dir, f), t);
  }
  return dir;
}

export function git(dir, ...args) {
  const r = spawnSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd: dir, encoding: "utf8" });
  if (r.status !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr}`);
  return r.stdout;
}

/**
 * A machine with no TeX Live, a CI runner's: TeX's files from Shelf for every
 * phitex the tests start (PHITEX_BROWSER_SHELF=1); the homes are the tests'
 * own, with no config in them.
 */
export const SHELF = process.env.PHITEX_BROWSER_SHELF === "1" ? ["--shelf"] : [];

/** A `phitex watch` in `dir`; `home` (config and cache) kept apart from the user's. */
export class Watch {
  constructor(dir, { file = "main.tex", args = [], home, pipe = true, env = {} } = {}) {
    this.dir = dir;
    this.out = "";
    this.home = home;
    const bin = process.env.PHITEX_BIN ?? "phitex";
    this.proc = spawn(bin, ["watch", ...SHELF, ...args, ...(file ? [file] : [])], {
      cwd: dir,
      stdio: ["pipe", "pipe", "pipe"],
      env: { ...process.env, ...(home ? { HOME: home, XDG_CONFIG_HOME: join(home, ".config") } : {}), BROWSER: "true", ...env },
    });
    for (const s of [this.proc.stdout, this.proc.stderr]) s.on("data", (d) => (this.out += d));
    this.exited = new Promise((ok) => this.proc.on("exit", (c) => ok(c)));
    Watch.all.add(this);
    Watch.made.push(this);
    this.exited.then(() => Watch.all.delete(this));
  }
  /** Every watch still running (a failed test's): killed by `killAll`. */
  static all = new Set();
  /** Every watch started since `report` last ran, running or not: what a failed test's said. */
  static made = [];
  static killAll() {
    for (const w of Watch.all) w.proc.kill("SIGKILL");
  }
  async url(ms = 240000) {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      const m = /http:\/\/127\.0\.0\.1:\d+\/[0-9a-f]+\//.exec(this.out);
      if (m) return m[0];
      // (a watch that stopped before it served the viewer: said now, not when the wait is up)
      if (this.proc.exitCode !== null || this.proc.signalCode !== null) throw new Error(`the watch exited (${this.proc.exitCode ?? this.proc.signalCode}) before its viewer's address: ${this.out}`);
      await sleep(50);
    }
    throw new Error(`no viewer address in: ${this.out}`);
  }
  key(k) {
    this.proc.stdin.write(`${k}\n`);
  }
  async stop() {
    this.proc.stdin.end();
    const c = await Promise.race([this.exited, sleep(15000).then(() => "late")]);
    if (c === "late") this.proc.kill("SIGKILL");
    return c;
  }
  write(f, t) {
    writeFileSync(join(this.dir, f), t);
  }
  read(f) {
    return readFileSync(join(this.dir, f), "utf8");
  }
}

function chromiumName() {
  if (process.env.CHROMIUM) return process.env.CHROMIUM;
  return spawnSync("sh", ["-c", "command -v chromium"]).status === 0 ? "chromium" : "google-chrome";
}

/** A headless browser with one tab per `tab()`. */
export class Browser {
  static async start() {
    const b = new Browser();
    b.data = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-chrome-"));
    b.proc = spawn(chromiumName(), ["--headless=new", "--no-sandbox", "--disable-gpu", "--no-first-run", "--window-size=1200,900", "--remote-debugging-port=0", `--user-data-dir=${b.data}`, "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
    // (ready when it says where DevTools listens, however long a cold runner takes; a browser that
    // exits first fails the start. A start that fails leaves no browser behind: one left running
    // kept the test runner alive until the job's time ran out)
    let err = "";
    b.port = await new Promise((ok, no) => {
      b.proc.stderr.on("data", (d) => {
        err += d;
        const m = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//.exec(err);
        if (m) ok(m[1]);
      });
      b.proc.on("error", (e) => no(new Error(`no browser: ${e.message}`)));
      b.proc.on("exit", (c, sig) => no(new Error(`no browser: it exited (${c ?? sig}): ${err}`)));
    }).catch(async (e) => {
      await b.stop();
      throw e;
    });
    return b;
  }
  async tabs() {
    return (await (await fetch(`http://127.0.0.1:${this.port}/json/list`)).json()).filter((t) => t.type === "page");
  }
  async tab(url = "about:blank") {
    const t = await (await fetch(`http://127.0.0.1:${this.port}/json/new?about:blank`, { method: "PUT" })).json();
    const tab = await Tab.attach(t, url);
    this.opened.push(tab);
    return tab;
  }
  /** The tabs opened since `report` last ran. */
  opened = [];
  /**
   * After a test (an `afterEach`): if it failed, what its watches printed
   * (their builds' lines, a failed build's errors) and what each of its tabs
   * showed (the bar, the problems' list) on stderr, so the failure says what
   * went wrong, not only what was waited for; then forgotten.
   */
  async report(t) {
    const watches = Watch.made.splice(0), tabs = this.opened.splice(0);
    if (t.passed) return;
    const out = [`--- ${t.name} failed: what it saw ---`];
    for (const [i, w] of watches.entries()) out.push(`watch ${i + 1} in ${w.dir}:`, w.out.length > 20000 ? `…${w.out.slice(-20000)}` : w.out);
    for (const [i, tab] of tabs.entries()) {
      const s = await tab.state().catch((e) => `? (${e.message})`);
      const probs = await tab.q(`$("#diags")?.innerText ?? null`).catch(() => null);
      out.push(`tab ${i + 1}: ${JSON.stringify(s)}`, `its problems: ${probs ?? "none shown"}`, `its errors: ${JSON.stringify(tab.errors)}`);
    }
    process.stderr.write(out.join("\n") + "\n");
  }
  async stop() {
    this.proc.kill("SIGKILL");
    await sleep(100);
    rmSync(this.data, { recursive: true, force: true, maxRetries: 3 });
  }
}

export class Tab {
  static async attach(t, url) {
    const tab = new Tab();
    tab.id = t.id;
    tab.errors = [];
    tab.sock = new WebSocket(t.webSocketDebuggerUrl);
    tab.waiting = new Map();
    tab.next = 1;
    tab.dialogs = [];
    tab.dialogAnswer = true;
    await new Promise((r) => tab.sock.addEventListener("open", r, { once: true }));
    tab.sock.addEventListener("message", (e) => tab.onMessage(JSON.parse(e.data)));
    await tab.send("Page.enable");
    await tab.send("Runtime.enable");
    const js = process.env.PHITEX_VIEWER_JS;
    if (js) await tab.send("Fetch.enable", { patterns: [{ urlPattern: "*viewer.js" }] });
    if (url !== "about:blank") await tab.go(url);
    return tab;
  }
  onMessage(m) {
    if (m.id && this.waiting.has(m.id)) {
      this.waiting.get(m.id)(m);
      this.waiting.delete(m.id);
      return;
    }
    if (m.method === "Tracing.dataCollected") this.traceEvents?.push(...m.params.value);
    if (m.method === "Tracing.tracingComplete") this.traceDone?.();
    if (m.method === "Runtime.exceptionThrown") this.errors.push(m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text);
    if (m.method === "Runtime.consoleAPICalled" && m.params.type === "error") this.errors.push(m.params.args.map((a) => a.value ?? a.description).join(" "));
    if (m.method === "Page.javascriptDialogOpening") {
      this.dialogs.push(m.params);
      void this.send("Page.handleJavaScriptDialog", { accept: this.dialogAnswer });
    }
    if (m.method === "Fetch.requestPaused") {
      const body = readFileSync(process.env.PHITEX_VIEWER_JS).toString("base64");
      void this.send("Fetch.fulfillRequest", { requestId: m.params.requestId, responseCode: 200, responseHeaders: [{ name: "Content-Type", value: "text/javascript; charset=utf-8" }], body });
    }
  }
  send(method, params = {}) {
    return new Promise((r, no) => {
      const id = this.next++;
      this.waiting.set(id, (m) => (m.error ? no(new Error(`${method}: ${m.error.message}`)) : r(m.result)));
      this.sock.send(JSON.stringify({ id, method, params }));
    });
  }
  async go(url) {
    await this.send("Page.navigate", { url });
  }
  async js(expr) {
    const r = await this.send("Runtime.evaluate", { expression: expr, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(`${expr}: ${r.exceptionDetails.exception?.description ?? r.exceptionDetails.text}`);
    return r.result.value;
  }
  /** An expression over `$`, an element by selector, in the panel's shadow root or the page. */
  q(body) {
    // (Changes' popover is in a shadow root of its own, #chg's, inside the panel's)
    return this.js(`(() => { const R = document.querySelector("phitex-preview")?.shadowRoot; const C = R?.querySelector("#chg")?.shadowRoot; const $ = (s) => R?.querySelector(s) ?? C?.querySelector(s) ?? document.querySelector(s); const $$ = (s) => [...(R?.querySelectorAll(s) ?? []), ...(C?.querySelectorAll(s) ?? []), ...document.querySelectorAll(s)]; return (${body}); })()`);
  }
  async until(body, what = body, ms = 60000) {
    const end = Date.now() + ms;
    for (;;) {
      // (the page still loading, its panel not there yet: asked again)
      let err;
      const v = await this.q(body).catch((e) => void (err = e));
      if (err && Date.now() > end) throw err;
      if (v) return v;
      if (Date.now() > end) {
        const s = await this.state().catch(() => "?");
        throw new Error(`waited ${ms} ms for ${what}; the page says: ${JSON.stringify(s)}`);
      }
      await sleep(50);
    }
  }
  /** What the bar says, for failures and logs. */
  state() {
    return this.q(`({ st: $("#st")?.innerText, title: document.title, bar: $("#phx-bar")?.innerText, pages: $("#pgn")?.textContent, probs: $("#b-probs")?.hidden === false ? $("#b-probs").innerText : null, diff: $("#diffbar")?.innerText })`);
  }
  /** The element's centre, in view; fails if another element is on top of it (a person could not click it). */
  async point(sel) {
    const r = await this.q(`(() => { const e = $(${JSON.stringify(sel)}); if (!e) return { no: "none" }; e.scrollIntoView({ block: "nearest", inline: "nearest" }); const b = e.getBoundingClientRect(); if (!b.width || !b.height) return { no: "not shown" }; const x = b.left + b.width / 2, y = b.top + b.height / 2; let t = document.elementFromPoint(x, y); while (t?.shadowRoot) { const i = t.shadowRoot.elementFromPoint(x, y); if (!i || i === t) break; t = i; } return { x, y, on: e === t || e.contains(t) || t?.contains(e) && false, top: t ? (t.id || (typeof t.className === "string" ? t.className : t.getAttribute("class")) || t.tagName) + " in " + (t.closest("[id]")?.id ?? t.getRootNode().host?.id ?? "") : "" }; })()`);
    if (r.no) throw new Error(`click ${sel}: ${r.no}`);
    if (!r.on) throw new Error(`click ${sel}: covered by ${r.top}`);
    return r;
  }
  async click(sel) {
    const { x, y } = await this.point(sel);
    await this.mouse(x, y);
  }
  async mouse(x, y, clickCount = 1) {
    await this.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
    await this.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount });
    await this.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount });
  }
  /** A press at (x0, y0), moved in steps with the button down, let go at (x1, y1): a drag that selects. */
  async drag(x0, y0, x1, y1, steps = 12) {
    await this.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: x0, y: y0 });
    await this.send("Input.dispatchMouseEvent", { type: "mousePressed", x: x0, y: y0, button: "left", clickCount: 1 });
    for (let i = 1; i <= steps; i++) {
      await this.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: x0 + ((x1 - x0) * i) / steps, y: y0 + ((y1 - y0) * i) / steps, button: "left", buttons: 1 });
      await sleep(16);
    }
    await this.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: x1, y: y1, button: "left", clickCount: 1 });
  }
  async key(key, code = key, vk = 0) {
    const base = { key, code, windowsVirtualKeyCode: vk };
    await this.send("Input.dispatchKeyEvent", { type: "keyDown", ...base, ...(key.length === 1 ? { text: key } : {}) });
    await this.send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
  }
  /** A DevTools trace (its events) of what `during` does: the timeline's, its frames' and its rasters'. */
  async trace(during) {
    this.traceEvents = [];
    const done = new Promise((r) => (this.traceDone = r));
    const cats = ["devtools.timeline", "disabled-by-default-devtools.timeline", "disabled-by-default-devtools.timeline.frame", "blink.user_timing", "cc", "viz", "benchmark", "input", "disabled-by-default-devtools.timeline.paint"];
    await this.send("Tracing.start", { transferMode: "ReportEvents", traceConfig: { includedCategories: cats, recordMode: "recordAsMuchAsPossible" } });
    await during();
    await this.send("Tracing.end");
    await done;
    const ev = this.traceEvents;
    this.traceEvents = null;
    return ev;
  }
  async shot(file) {
    const r = await this.send("Page.captureScreenshot", { format: "png" });
    writeFileSync(file, Buffer.from(r.data, "base64"));
  }
  close() {
    this.sock.close();
  }
}
