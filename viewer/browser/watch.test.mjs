// The watch's viewer in a real browser against a real `phitex watch`: what a
// person clicks and sees (lib.mjs). Each test reproduces a bug a user
// reported, then checks it stays fixed.
//
//   PHITEX_BIN=target/fastdev/phitex node --test --test-concurrency=1 viewer/browser/watch.test.mjs
import { test, before, after, afterEach } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Browser, SHELF, Watch, project, sleep, git } from "./lib.mjs";

// (the PDFs dated alike: an edited one compared with a full build)
process.env.SOURCE_DATE_EPOCH = "0";
process.env.FORCE_SOURCE_DATE = "1";
const home = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
process.env.PHITEX_CACHE_DIR ??= join(home, "cache");
let browser;
before(async () => (browser = await Browser.start()));
after(async () => (Watch.killAll(), await browser?.stop()));
// (a failed test: what its watches printed and its tabs showed)
afterEach(async (t) => browser?.report(t));

const doc = (body, pre = "") => `\\documentclass{article}\n${pre}\\begin{document}\n${body}\n\\end{document}\n`;

/** A watch on `files` and a tab on its viewer, its first page in. */
async function open(files, { args = [], pages = true, at = home, env = {} } = {}) {
  const dir = project(files);
  const w = new Watch(dir, { home: at, args, env });
  const t = await browser.tab(await w.url());
  if (pages) await t.until(`+$("#pgn")?.textContent > 0`, "the first page", 240000);
  return { dir, w, t };
}
/**
 * `t` reloaded, its new document's: Page.reload answers before the navigation, and a wait that
 * followed it at once read the old document (its pages, its column) and went on there (CI's
 * runner, 1.2 s for a whole test: a key pressed in the page about to go).
 */
async function reloaded(t) {
  await t.js(`window.__phxOld = 1`);
  await t.send("Page.reload");
  await t.until(`!window.__phxOld && document.readyState !== "loading"`, "the reloaded document", 30000);
}
const builds = (w) => (w.out.match(/^(ok|failed|no output|✓|✗|⚠):?\s+\d+/gm) ?? []).length;
const waitBuild = async (w, n, ms = 60000) => {
  const end = Date.now() + ms;
  while (builds(w) < n) {
    if (Date.now() > end) throw new Error(`no build ${n}: ${w.out}`);
    await sleep(50);
  }
  await sleep(300);
};

test("Clean rebuild builds again from nothing; Rebuild reads the files again (item 4)", async () => {
  const { w, t } = await open({ "main.tex": doc("Hello.") });
  await waitBuild(w, 1);
  await t.click("#go");
  await waitBuild(w, 2);
  assert.match(w.out, /2\s+asked: \d+ inputs checked, \d+ read again/);
  await t.click("#b-rec");
  await t.click("#r-clean");
  await waitBuild(w, 3);
  // (a new session on the target resolved again, its first build a clean one: numbered from 1)
  const again = w.out.split("a clean rebuild was asked: a new session\n");
  assert.equal(again.length, 2, `the new session said: ${w.out}`);
  assert.match(again[1], /^ok:\s+1\s+clean build/m);
  await w.stop();
});

test("the viewer's language is `language` in the user's phitex.toml: Arabic right to left, the pages left to right; changed, the page served again is in the new one; the terminal stays English", async () => {
  const { execFileSync } = await import("node:child_process");
  const at = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  const config = (v) => execFileSync(process.env.PHITEX_BIN ?? "phitex", ["config", "language", v], { env: { ...process.env, HOME: at, XDG_CONFIG_HOME: join(at, ".config") } });
  config("ar");
  const { w, t } = await open({ "main.tex": doc("Hello.") }, { at });
  await waitBuild(w, 1);
  assert.deepEqual(await t.q(`[document.documentElement.lang, document.documentElement.dir]`), ["ar", "rtl"]);
  assert.equal(await t.q(`$("#go")?.textContent.trim()`), "إعادة البناء");
  // (the PDF's pages are never mirrored)
  assert.equal(await t.q(`getComputedStyle($("#viewer .slot")).direction`), "ltr");
  config("es");
  await reloaded(t);
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page", 60000);
  assert.deepEqual(await t.q(`[document.documentElement.lang, document.documentElement.dir]`), ["es", "ltr"]);
  assert.equal(await t.q(`$("#go")?.textContent.trim()`), "Regenerar");
  assert.match(w.out, /^ok:\s+1/m);
  await w.stop();
});

/**
 * The first page drawn as a person meets it: its opacity through its
 * ancestors, any filter, whether it takes the pointer, and whether a click
 * at its middle lands on it (nothing dimmed, nothing laid over it).
 */
const CRISP = `(() => { const s = $("#viewer .slot"); if (!s) return "no page"; let o = 1, f = ""; for (let e = s; e && e.nodeType === 1; e = e.parentElement) { const c = getComputedStyle(e); o *= +c.opacity; if (c.filter !== "none") f = c.filter; if (c.visibility === "hidden") return "hidden"; } const r = s.getBoundingClientRect(); const hit = document.querySelector("phitex-preview").shadowRoot.elementFromPoint(r.left + r.width / 2, r.top + Math.min(r.height / 2, 200)); return { o, f, pe: getComputedStyle(s).pointerEvents, hit: !!hit && s.contains(hit) }; })()`;
const CRISP_IS = { o: 1, f: "", pe: "auto", hit: true };

test("a page that is ready is never dimmed by a build: one that ships none, a new watch's build from nothing keep the last pages crisp and usable; the watch lost dims them until taken in (a click, Dismiss) or until it is back; a clean rebuild plays the opening (the user: rebuilding the new version dimmed the pages)", async () => {
  const { dir, w, t } = await open({ "main.tex": doc("Hello, a first page.") });
  await waitBuild(w, 1);
  // (the first page drawn: the opening, up from the panel's first showing, dives into it first)
  await t.until(`JSON.stringify(${CRISP}) === ${JSON.stringify(JSON.stringify(CRISP_IS))}`, "the first page drawn", 10000).catch(() => {});
  assert.deepEqual(await t.q(CRISP), CRISP_IS, "the first page");
  // (a build that ships no page: the last pages as they are, a strip saying so)
  w.write("main.tex", doc(""));
  await waitBuild(w, 2);
  // (pdflatex's "No pages of output.": no error, no output, never an ok)
  assert.match(w.out, /^no output:\s+2\s/m);
  await t.until(`$("#stage").classList.contains("stale")`, "the strip: the last complete render");
  assert.match(await t.q(`$("#banner").textContent`), /^This build produced no pages\. Showing the last complete version\./, "the strip: the cause first, then what is shown");
  assert.deepEqual(await t.q(CRISP), CRISP_IS, "the last pages after a build that shipped none");
  // (the watch gone: the pages dimmed until taken in, the strip saying the engine is lost, with Dismiss)
  const DIM = { ...CRISP_IS, o: 0.4 };
  const strip = `[$("#stage").classList.contains("offline"), getComputedStyle($("#gonex")).display !== "none"]`;
  await w.stop();
  await t.until(`$("#stage").classList.contains("offline")`, "the strip: the engine lost");
  assert.deepEqual(await t.q(CRISP), DIM, "the last pages dimmed, the watch gone");
  assert.deepEqual(await t.q(strip), [true, true], "the strip, with Dismiss");
  // (a click on the dimmed pages takes it in: undimmed and usable, the strip still saying so, Dismiss gone)
  const mid = await t.q(`(() => { const r = $("#viewer .slot").getBoundingClientRect(); return [r.left + r.width / 2, r.top + Math.min(r.height / 2, 200)]; })()`);
  await t.mouse(mid[0], mid[1]);
  await t.until(`!$("#stage").classList.contains("unacked")`, "undimmed by the click");
  assert.deepEqual(await t.q(CRISP), CRISP_IS, "the last pages crisp once the outage is taken in");
  assert.deepEqual(await t.q(strip), [true, false], "the strip still saying the engine is lost");
  // (not dimmed again for the same outage, the tab still trying to join)
  await sleep(4000);
  assert.deepEqual(await t.q(CRISP), CRISP_IS, "not dimmed again for the same outage");
  // (a new watch, its build from nothing: every look at the pages until its own is in finds them crisp)
  w.write("main.tex", doc("Back again, a new watch."));
  let w2 = new Watch(dir, { home });
  const back = `[...$$(".slot")].some((s) => s.textContent.includes("Back again"))`;
  const seen = [];
  for (const end = Date.now() + 240000; Date.now() < end && !(await t.q(back)); await sleep(40)) seen.push(JSON.stringify(await t.q(CRISP)));
  assert.ok(await t.q(back), "the new watch's page");
  assert.deepEqual([...new Set(seen)], [JSON.stringify(CRISP_IS)], "crisp at every look through the new watch's build");
  assert.equal(await t.q(`$("#stage").className.split(" ").filter((c) => c === "stale" || c === "offline" || c === "unacked").join()`), "", "no strip once its page is in");
  // (another outage, not taken in: dimmed, then undimmed by itself once a watch is back)
  await w2.stop();
  await t.until(`$("#stage").classList.contains("unacked")`, "dimmed again: a new outage");
  assert.deepEqual(await t.q(CRISP), DIM, "the pages dimmed for the new outage");
  w2 = new Watch(dir, { home });
  await t.until(`!$("#stage").classList.contains("offline") && !$("#stage").classList.contains("unacked")`, "undimmed by itself, the watch back", 60000);
  assert.deepEqual(await t.q(CRISP), CRISP_IS, "crisp once the watch is back, nothing taken in");
  await waitBuild(w2, 1);
  // (a clean rebuild: the opening plays at once, until the new build's first page)
  assert.equal(await t.q(`($("#b-rec").click(), $("#r-clean").click(), $("#opening").hidden)`), false, "the opening up at the clean rebuild");
  await waitBuild(w2, 2);
  await t.until(`$("#opening").hidden`, "the opening gone once the new page is in");
  assert.deepEqual(await t.q(CRISP), CRISP_IS, "the new page after the clean rebuild");
  await w2.stop();
});

test("a build with errors says its time; the badge counts the last build's errors only (items 9, 27)", async () => {
  const good = doc("Hello."), bad = doc("Hello \\nosuch.");
  const { w, t } = await open({ "main.tex": good });
  await waitBuild(w, 1);
  w.write("main.tex", bad);
  await waitBuild(w, 2);
  await t.until(`/^1 error · .+· \\d/.test($("#st").innerText.replace(/\\n/g, " "))`, "the time beside the errors");
  assert.equal(await t.q(`$("#phx-bar .new").textContent`), "1 error");
  w.write("main.tex", good);
  await waitBuild(w, 3);
  await t.until(`$("#phx-bar .new").hidden`, "the badge gone once the error is fixed");
  await w.stop();
});

test("LaTeX's errors have their line and a mark on the page; a missing package says which (items 16, 17)", async () => {
  {
    const { w, t } = await open({ "main.tex": doc("Hi.\n\\begin{itemize}\n\\end{itemize}\nMore text after it.") });
    await t.until(`$$(".slot .culprit").length > 0`, "the underline");
    const d = await t.q(`$("#diags").innerText`);
    assert.match(d, /Something's wrong--perhaps a missing \\item/);
    assert.match(d, /main\.tex:5/);
    await w.stop();
  }
  {
    const { w, t } = await open({ "main.tex": doc("Hi.", "\\usepackage{nosuchpackagehere}\n") }, { pages: false });
    await t.until(`/nosuchpackagehere\\.sty' not found/.test($("#diags").innerText)`, "the missing file named");
    await w.stop();
  }
});

test("a .bib edited while watching is read again (item 17)", async () => {
  const main = doc("Hi \\cite{x}.\n\n\\bibliographystyle{plain}\n\\bibliography{refs}");
  const { w, t } = await open({ "main.tex": main, "refs.bib": "" });
  // (the citation's warning says the key is not in refs.bib; BibTeX's own of it is the same problem, said once)
  await t.until(`/x is cited but not in refs\\.bib/.test($("#diags").innerText)`, "the warning");
  w.write("refs.bib", "@book{x,title={T},author={A B},year=2000,publisher={P}}\n");
  await t.until(`!/is cited but not in refs\\.bib/.test($("#diags").innerText)`, "the entry found");
  await w.stop();
});

/**
 * ± Changes opened, Diff: the last commit (one end, the picker's first row) against the
 * working tree (the other, its row above), its `n` changes counted in the popover's footer.
 */
async function compareWith(t, n, asked = () => {}) {
  if (await t.q(`!!$(".tip [data-t=skip]") && !$(".tip").hidden`)) await t.click(".tip [data-t=skip]");
  await t.click("#b-changes");
  await t.until(`!$(".chg-pop").hidden`, "the popover");
  await t.click("#chg-start");
  await t.until(`$$(".phx-commits .row[data-i]").length > 0`, "the commits");
  await t.click(".phx-commits .row[data-i='0']");
  await t.click(".phx-commits .row:not([data-i]):not(.skel)");
  await asked();
  await t.until(`$(".chg-pop .foot [aria-live]")?.textContent === "${n} changes"`, "the diff", 120000);
}

/**
 * The diff bar's Next pressed: the page (from 1) the change was shown on,
 * once its mark is there (a mark of this press's, not the last one's) and
 * that page is the one in view.
 */
async function nextChange(t, pressed = async () => {}) {
  await t.q(`$$(".mark.fnd.cur").forEach((m) => (m.dataset.was = "")) ?? 1`);
  await t.click("#chg-next");
  await pressed();
  const k = await t.until(`(() => { const m = $$(".mark.fnd.cur").find((m) => m.dataset.was === undefined); return m ? +m.closest(".slot").dataset.k + 1 : 0; })()`, "the change marked on its page", 120000);
  await t.until(`+$("#pgin").value === ${k}`, `page ${k} in view, the change's`);
  return k;
}

test("Next change goes to the page of that change; Diff's settings float over the pages (items 24, 22)", async () => {
  const para = (i, w) => `Paragraph ${i} ${w} ` + "lorem ipsum dolor sit amet ".repeat(30) + "\n\n";
  const body = (w) => Array.from({ length: 30 }, (_, i) => para(i, i % 10 === 0 ? w : "same")).join("");
  const dir = project({ "main.tex": doc(body("alpha")) });
  git(dir, "init", "-q");
  git(dir, "add", ".");
  git(dir, "commit", "-qm", "one");
  const w = new Watch(dir, { home });
  w.write("main.tex", doc(body("beta")));
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 3`, "the pages");
  await compareWith(t, 3);
  const pages = [];
  for (let i = 0; i < 3; i++) pages.push(await nextChange(t));
  assert.ok(pages[0] < pages[1] && pages[1] < pages[2], `each change on its own page, further on: ${pages}`);
  await t.click("#chg-gear");
  const box = await t.q(`(() => { const b = $(".chg-pop").getBoundingClientRect(), s = $("#stage").getBoundingClientRect(); return { pos: getComputedStyle($(".chg-pop")).position, over: b.left > s.left && b.right <= s.right + 1 }; })()`);
  assert.deepEqual(box, { pos: "fixed", over: true }, "a popover over the pages, not a column beside them");
  // (a look chosen: its preview at once, the diff typeset again in it)
  await t.click(`[data-look="ins"][data-v="mark"]`);
  await t.until(`$('#chg-look [data-look="ins"][data-v="mark"]').getAttribute("aria-pressed") === "true"`, "the marker look");
  await w.stop();
});

test("Compare started while the document is typeset, Next pressed while the diff is: each change shown on its page once the diff's are in (#49)", async () => {
  // (a long document: its build and the diff's take seconds, pages streamed
  // as they go; the changes far apart, each paragraph's number on its page.
  // The first build is held after paragraph 60, its first pages streamed, by
  // a command that says it waits and waits for this test's word, given once
  // Compare is asked: Compare is asked while that build is open by
  // construction. CI's runner had built all 400 paragraphs by the time page
  // 4 showed, a Compare asked after it)
  const at = [0, 150, 300];
  const gate = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-hold-"));
  const hold = `\\immediate\\write18{touch '${gate}/held'; until [ -e '${gate}/go' ]; do sleep 0.05; done}\n\n`;
  const para = (i, w) => `Paragraph ${i} ${w} ` + "lorem ipsum dolor sit amet ".repeat(30) + "\n\n" + (i === 60 ? hold : "");
  const body = (w) => Array.from({ length: 400 }, (_, i) => para(i, at.includes(i) ? w : "same")).join("");
  const dir = project({ "main.tex": doc(body("alpha")) });
  git(dir, "init", "-q");
  git(dir, "add", ".");
  git(dir, "commit", "-qm", "one");
  writeFileSync(join(dir, "main.tex"), doc(body("beta")));
  // (a home of its own: the tip its tab shows is the first, beside the status, not one over the diff bar)
  const w = new Watch(dir, { home: mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-")), args: ["--shell-escape"] });
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 3`, "the first pages");
  for (const end = Date.now() + 120000; !existsSync(join(gate, "held")); await sleep(50)) if (Date.now() > end) throw new Error(`the first build never came to its hold: ${w.out}`);
  assert.equal(builds(w), 0, "Compare asked while the document's first build streams its pages");
  await compareWith(t, 3, () => writeFileSync(join(gate, "go"), ""));
  // (the changes counted at once, Next pressed then: the diff not typeset
  // yet, no change placed, none marked along the scrollbar)
  const pages = [await nextChange(t, async () => assert.equal(await t.q(`$$("#smarks i.change").length`), 0, "Next pressed before the changes were placed"))];
  for (let i = 1; i < 3; i++) pages.push(await nextChange(t));
  assert.ok(pages[0] < pages[1] && pages[1] < pages[2], `each change on its own page, further on: ${pages}`);
  for (const [i, k] of pages.entries())
    await t.until(`(() => { const l = $$(".slot")[${k - 1}]?.querySelector(".phx-text"); return !!l && !l.hasAttribute("data-pending") && /Paragraph ${at[i]} (alpha\\s*)?beta/.test(l.textContent); })()`, `paragraph ${at[i]}'s change on page ${k}`);
  assert.deepEqual(t.errors, []);
  await w.stop();
});

test("the pages a first build streamed sync while it runs: a double-click on page 1 goes to its source, the editor's cursor is marked on it, before the build ends", async () => {
  // (a long document whose first build is held after paragraph 40 by a
  // command that waits for this test's word: its first pages streamed and
  // shown, the build open by construction while they are used)
  const gate = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-hold-"));
  const hold = `\\immediate\\write18{touch '${gate}/held'; until [ -e '${gate}/go' ]; do sleep 0.05; done}\n\n`;
  const para = (i) => `Paragraph ${i} ${i === 2 ? "Quokka" : i === 3 ? "Wombat" : "same"} ` + "lorem ipsum dolor sit amet ".repeat(30) + "\n\n" + (i === 40 ? hold : "");
  const text = doc(Array.from({ length: 120 }, (_, i) => para(i)).join(""));
  const dir = realpathSync(project({ "main.tex": text }));
  const w = new Watch(dir, { home: mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-")), args: ["--shell-escape", "--lsp"] });
  const lsp = (m) => {
    const b = JSON.stringify({ jsonrpc: "2.0", ...m });
    w.proc.stdin.write(`Content-Length: ${Buffer.byteLength(b)}\r\n\r\n${b}`);
  };
  const uri = `file://${dir}/main.tex`;
  lsp({ id: 1, method: "initialize", params: { processId: null, rootUri: `file://${dir}`, initializationOptions: { phitexCursor: true }, capabilities: {} } });
  lsp({ method: "initialized", params: {} });
  lsp({ method: "textDocument/didOpen", params: { textDocument: { uri, languageId: "latex", version: 1, text } } });
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 1`, "the first pages", 240000);
  for (const end = Date.now() + 240000; !existsSync(join(gate, "held")); await sleep(50)) if (Date.now() > end) throw new Error(`the first build never came to its hold: ${w.out}`);
  const shown = Date.now();
  const building = async () => /Building/.test(await t.q(`document.title`)) && !w.out.includes(`"state":"ready"`);
  assert.ok(await building(), "the first build still runs");
  // (a double-click on page 1's word: the source line said, while held)
  // (its place from page 1's text layer: find reads the build's text, none yet)
  const word = `(() => { const l = $$(".slot")[0]?.querySelector(".phx-text"); if (!l || l.hasAttribute("data-pending")) return null; const w = document.createTreeWalker(l, NodeFilter.SHOW_TEXT); for (let n; (n = w.nextNode()); ) { const i = n.data.indexOf("Quokka"); if (i < 0) continue; n.parentElement.scrollIntoView({ block: "center" }); const r = document.createRange(); r.setStart(n, i + 1); r.setEnd(n, i + 5); const b = r.getBoundingClientRect(); return b.width ? { x: b.left + b.width / 2, y: b.top + b.height / 2 } : null; } return null; })()`;
  await t.until(word, "the word on page 1");
  await sleep(800);
  const at = await t.until(word, "the word on page 1, in view");
  const from = w.out.length;
  await t.mouse(at.x, at.y, 1);
  await t.mouse(at.x, at.y, 2);
  for (const end = Date.now() + 15000; !/source: main\.tex:\d+/.test(w.out.slice(from)); await sleep(50)) if (Date.now() > end) throw new Error(`no source while the build runs: ${w.out.slice(from)}`);
  const synced = Date.now();
  const lines = text.split("\n");
  assert.equal(+/source: main\.tex:(\d+)/.exec(w.out.slice(from))[1], lines.findIndex((l) => l.includes("Quokka")) + 1, "the word's own line");
  // (the editor's cursor in paragraph 3's word: marked on its page, while held)
  const L = lines.findIndex((l) => l.includes("Wombat"));
  const position = { line: L, character: lines[L].indexOf("Wombat") + 2 };
  lsp({ method: "phitex/cursor", params: { textDocument: { uri }, position, range: { start: position, end: position } } });
  await t.until(`$$(".mark:not(.sel):not(.fnd):not(.seltext)").length === 1`, "the cursor's word marked", 15000);
  const followed = Date.now();
  assert.ok(await building(), "synced while the first build runs");
  console.log(`# streamed sync: double-click ${synced - shown} ms, cursor ${followed - synced} ms after`);
  writeFileSync(join(gate, "go"), "");
  for (const end = Date.now() + 240000; !w.out.includes(`"state":"ready"`); await sleep(50)) if (Date.now() > end) throw new Error(`the build never ended: ${w.out.slice(-2000)}`);
  assert.deepEqual(t.errors, []);
  w.proc.kill();
});

test("a double-click finds its source after comment lines were added above it (item 18)", async () => {
  const text = (pre) => doc(`${pre}Zebra words here.\n\nSecond paragraph Quokka.`);
  const { w, t } = await open({ "main.tex": text("") });
  const dbl = async () => {
    await t.q(`(() => { const i = $("#findq"); $("#find").hidden = false; i.value = "Quokka"; i.dispatchEvent(new Event("input", { bubbles: true })); return 1; })()`);
    const at = await t.until(`(() => { const m = $(".mark.fnd"); if (!m) return null; const r = m.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()`, "the word found");
    const from = w.out.length;
    await t.mouse(at.x, at.y, 1);
    await t.mouse(at.x, at.y, 2);
    const end = Date.now() + 10000;
    while (!/source: main\.tex:\d+/.test(w.out.slice(from)) && Date.now() < end) await sleep(50);
    return /source: (main\.tex:\d+:\d+)/.exec(w.out.slice(from))?.[1];
  };
  const before = await dbl();
  w.write("main.tex", text("%\n%\n%\n%\n%\n"));
  await waitBuild(w, 2);
  await sleep(1500);
  const after = await dbl();
  const [, l0, c0] = before.split(":"), [, l1, c1] = after.split(":");
  assert.equal(+l1, +l0 + 5, `${before} -> ${after}`);
  assert.equal(c1, c0, `${before} -> ${after}`);
  await w.stop();
});

test("a double-click on a float's text on page 2 of a two-column paper goes to its own line: the figure*'s caption and subcaptions, a TikZ node's text (#47)", async () => {
  const text = readFileSync(new URL("../../oracle/fixtures/latex/origins/floats2col.tex", import.meta.url), "utf8");
  const lineOf = (s) => text.slice(0, text.indexOf(s)).split("\n").length;
  const { w, t } = await open({ "main.tex": text });
  await t.until(`+$("#pgn")?.textContent >= 2`, "page 2", 240000);
  await sleep(1500);
  /** Each place find marks `word` at, double-clicked: the source line the watch said, in the pages' order. */
  const lines = async (word) => {
    await t.q(`(() => { const i = $("#findq"); $("#find").hidden = false; i.value = ${JSON.stringify(word)}; i.dispatchEvent(new Event("input", { bubbles: true })); return 1; })()`);
    const n = await t.until(`$$(".mark.fnd").length`, `${word} found`);
    const out = [];
    for (let k = 0; k < n; k++) {
      const at = await t.until(`(() => { const m = $$(".mark.fnd")[${k}]; if (!m) return null; m.scrollIntoView({ block: "center" }); const r = m.getBoundingClientRect(); return r.width ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null; })()`, `${word} ${k + 1} shown`);
      await sleep(300);
      const from = w.out.length;
      await t.mouse(at.x, at.y, 1);
      await t.mouse(at.x, at.y, 2);
      const end = Date.now() + 10000;
      while (!/source: main\.tex:\d+/.test(w.out.slice(from)) && Date.now() < end) await sleep(50);
      out.push(+(/source: main\.tex:(\d+)/.exec(w.out.slice(from))?.[1] ?? 0));
    }
    // (find closed, its marks gone: the next word's are its own)
    await t.q(`(() => { const i = $("#findq"); i.value = ""; i.dispatchEvent(new Event("input", { bubbles: true })); $("#find").hidden = true; return 1; })()`);
    await t.until(`$$(".mark.fnd").length === 0`, "find's marks gone");
    return out;
  };
  // (the figure*'s caption and subcaptions; the TikZ nodes' texts, then the figure's caption that names them again)
  assert.deepEqual(await lines("Harbour"), [lineOf("\\caption{Harbour")]);
  assert.deepEqual(await lines("Lanterns"), [lineOf("\\caption{Lanterns")]);
  assert.deepEqual(await lines("kettles"), [lineOf("\\caption{Copper kettles")]);
  assert.deepEqual(await lines("Granite"), [lineOf("{Granite pit}"), lineOf("\\caption{Stone travels")]);
  assert.deepEqual(await lines("Marble"), [lineOf("{Marble quarry}"), lineOf("\\caption{Stone travels")]);
  await w.stop();
});

test("Esc clears the highlights on the pages (item 21)", async () => {
  const { w, t } = await open({ "main.tex": doc("Find Quokka here.") });
  await t.q(`(() => { const i = $("#findq"); $("#find").hidden = false; i.value = "Quokka"; i.dispatchEvent(new Event("input", { bubbles: true })); return 1; })()`);
  await t.until(`$$(".mark").length > 0`, "a highlight");
  await t.click("#stage");
  await t.key("Escape", "Escape", 27);
  await t.until(`$$(".mark").length === 0`, "the highlight gone");
  await w.stop();
});

test("the watch writes nothing into the folder unless asked (item 26)", async () => {
  const { dir, w } = await open({ "main.tex": doc("Hello.") });
  await waitBuild(w, 1);
  w.write("main.tex", doc("Hello again."));
  await waitBuild(w, 2);
  await w.stop();
  assert.deepEqual(readdirSync(dir).sort(), ["main.tex"]);
  const { dir: d2, w: w2 } = await open({ "main.tex": doc("Hello.") }, { args: ["--write"] });
  await waitBuild(w2, 1);
  await w2.stop();
  assert.ok(existsSync(join(d2, "main.pdf")) && existsSync(join(d2, "main.synctex.gz")), readdirSync(d2).join(" "));
});

test("the same document is served at the same address; its tab joins again by itself (item 5)", async () => {
  const dir = project({ "main.tex": doc("Hello.") });
  const w = new Watch(dir, { home });
  const url = await w.url();
  const t = await browser.tab(url);
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page");
  await w.stop();
  await t.until(`/not connected/i.test($("#phx-bar").innerText)`, "the tab sees the watch go");
  const w2 = new Watch(dir, { home });
  assert.equal(await w2.url(), url);
  await t.until(`!/not connected/i.test($("#phx-bar").innerText)`, "the tab back on its own", 15000);
  await w2.stop();
});

test("Skip on the tips holds on another port and another document (item 6)", async () => {
  // (a user who has seen no tip yet: every tab above saw the first one)
  const fresh = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  const { w, t } = await open({ "main.tex": doc("One.") }, { at: fresh });
  await t.until(`!$("#tip").hidden`, "the tips");
  await t.click("#tip button[data-t='skip']");
  await t.until(`$("#tip").hidden`, "the tips gone");
  await sleep(500);
  await w.stop();
  assert.match(readFileSync(join(fresh, ".config", "phitex", "phitex.toml"), "utf8"), /tips-seen = \[/);
  // (another folder: another document, another port, another origin for the browser's storage)
  const { w: w2, t: t2 } = await open({ "main.tex": doc("Two, elsewhere.") }, { at: fresh });
  await sleep(2500);
  assert.equal(await t2.q(`$("#tip").hidden`), true, "no tips again");
  await w2.stop();
});

/** `phitex build` of a copy of `dir`'s sources (its outputs left out): the cold PDF an edited one must equal. */
async function coldPdf(dir, main = "main.tex") {
  const { cpSync } = await import("node:fs");
  const { spawnSync } = await import("node:child_process");
  const copy = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-cold-"));
  cpSync(dir, copy, { recursive: true, filter: (p) => !/\.(pdf|log|aux|synctex\.gz)$/.test(p) || /fig/.test(p) });
  const r = spawnSync(process.env.PHITEX_BIN ?? "phitex", ["build", ...SHELF, "--no-synctex", main], { cwd: copy, env: { ...process.env, HOME: home } });
  if (r.status !== 0) throw new Error(`cold build: ${r.stderr}`);
  return readFileSync(join(copy, main.replace(/\.tex$/, ".pdf")));
}

test("a figure or a file of any extension replaced on disk rebuilds, as a full build makes it (images, unlisted extensions)", async () => {
  const { spawnSync } = await import("node:child_process");
  const { writeFileSync, copyFileSync, renameSync } = await import("node:fs");
  const { dirname, basename } = await import("node:path");
  // (ImageMagick 7's magick, else 6's convert: an Ubuntu runner has only convert)
  const im = spawnSync("magick", ["-version"]).status === 0 ? "magick" : "convert";
  // (drawn beside it, then renamed over it: a figure replaced whole, as a
  // plotting tool's save does. Drawn in place, ImageMagick 6 on the CI runner
  // left the watch a file it closed before it was whole, and that build
  // failed reading it (issue #36); this test is about a replaced figure)
  const magick = (args, out) => {
    const tmp = join(dirname(out), `.tmp-${Date.now()}-${basename(out)}`);
    const r = spawnSync(im, [...args, tmp]);
    if (r.status !== 0) throw new Error(`${im} failed: ${r.error ?? r.stderr}`);
    renameSync(tmp, out);
  };
  const tex = doc("Figures.\n\n\\includegraphics{figpng}\n\\includegraphics{figjpg}\n\\includegraphics[width=3cm]{figpdf}\n\n\\input{notes.md}", "\\usepackage{graphicx}\n");
  const dir = project({ "main.tex": tex, "notes.md": "Notes one.\n" });
  // (the PDF figure made elsewhere, copied in: its own build's files stay out of the project)
  const side = project({ "inc.tex": doc("Inner text A.") });
  const figure = (text) => {
    writeFileSync(join(side, "inc.tex"), doc(text));
    spawnSync(process.env.PHITEX_BIN ?? "phitex", ["build", ...SHELF, "--no-synctex", "inc.tex"], { cwd: side, env: { ...process.env, HOME: home } });
    copyFileSync(join(side, "inc.pdf"), join(dir, "figpdf.pdf"));
  };
  magick(["-size", "40x30", "xc:red"], join(dir, "figpng.png"));
  magick(["-size", "40x30", "xc:blue"], join(dir, "figjpg.jpg"));
  // (a PDF figure with fonts in it: a page PhiTeX built)
  figure("Inner text A.");
  const w = new Watch(dir, { home, args: ["--write", "--exact"] });
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page");
  await waitBuild(w, 1);
  const edits = [
    // (the same size, another picture: the page's boxes are the same, its picture not)
    ["figpng.png", () => magick(["-size", "40x30", "xc:green"], join(dir, "figpng.png"))],
    ["figjpg.jpg", () => magick(["-size", "40x30", "xc:yellow"], join(dir, "figjpg.jpg"))],
    ["figpdf.pdf", () => figure("Inner text B.")],
    ["notes.md", () => writeFileSync(join(dir, "notes.md"), "Notes two, edited.\n")],
  ];
  let n = 1;
  for (const [name, edit] of edits) {
    const before = readFileSync(join(dir, "main.pdf"));
    edit();
    n++;
    await waitBuild(w, n);
    await sleep(800);
    const now = readFileSync(join(dir, "main.pdf"));
    assert.notDeepEqual(now, before, `${name}: the PDF changed`);
    assert.match(w.out, new RegExp(`\\b${n}\\s+${name.replace(".", "\\.")}\\s+pages? \\d`), `${name}: the build says why, and that a page changed`);
    await t.until(`$("#phx-bar").innerText.includes("build ${n} ")`, `the viewer told of build ${n}`);
    assert.ok(now.equals(await coldPdf(dir)), `${name}: the edited PDF is a full build's`);
  }
  await w.stop();
});

/** The problems' popover open (an error may have opened it already). */
async function problems(t) {
  await t.until(`$("#b-probs") && !$("#b-probs").hidden`, "the problems' button");
  await sleep(300);
  if (await t.q(`$("#logs").hidden`)) await t.click("#b-probs");
}
/** The rectangle of `word` on the pages, as find marks it (find closed after). */
async function wordAt(t, word) {
  await t.q(`(() => { const i = $("#findq"); $("#find").hidden = false; i.value = ${JSON.stringify(word)}; i.dispatchEvent(new Event("input", { bubbles: true })); return 1; })()`);
  // (its mark as a reader sees it: shown, on a page whose size is known)
  const r = await t.until(`(() => { const m = $(".mark.fnd"); if (!m || !m.checkVisibility({ visibilityProperty: true })) return null; const r = m.getBoundingClientRect(); return { l: r.left, r: r.right, t: r.top, b: r.bottom, n: $$(".mark.fnd").length }; })()`, `${word} found`);
  await t.q(`(() => { const i = $("#findq"); i.value = ""; i.dispatchEvent(new Event("input", { bubbles: true })); $("#find").hidden = true; return 1; })()`);
  await t.until(`$$(".mark.fnd").length === 0`, "find's marks gone");
  return r;
}
/** The selected text on the pages, and its blocks (`.mark.seltext`) by line: [top, count, gaps]. */
const selected = (t) =>
  t.q(`(() => { const s = (R.getSelection?.() ?? getSelection()); const bs = $$(".mark.seltext").map((m) => m.getBoundingClientRect()); const lines = new Map(); for (const b of bs) { const k = Math.round(b.top); (lines.get(k) ?? lines.set(k, []).get(k)).push(b); } return { text: s?.toString() ?? "", blocks: bs.length, lines: [...lines.values()].map((l) => l.length) }; })()`);

test("a selection is one block a line; its text has its spaces, no space inside a kerned word, and ligatures as letters (selection)", async () => {
  const words = "Quokka office efficient AVAWATER Toyota waffle fluffy official ".repeat(3);
  const { w, t } = await open({ "main.tex": doc(`Start ${words}\n\n\\parbox{4cm}{Narrow incomprehensibilities characteristically unconstitutional Zebra end.}`) });
  const a = await wordAt(t, "Quokka"), b = await wordAt(t, "Zebra");
  // (across words and lines, into the narrow box with its hyphenated breaks)
  await t.drag(a.l + 1, (a.t + a.b) / 2, b.r - 1, (b.t + b.b) / 2);
  await sleep(300);
  const s = await selected(t);
  assert.ok(s.lines.length >= 3, `several lines: ${JSON.stringify(s.lines)}`);
  assert.ok(s.lines.every((n) => n === 1), `one block a line: ${JSON.stringify(s.lines)}`);
  const flat = s.text.replace(/\s+/g, " ");
  assert.match(flat, /^Quokka office efficient AVAWATER Toyota waffle fluffy official Quokka/, `words and their spaces: ${JSON.stringify(s.text.slice(0, 120))}`);
  assert.doesNotMatch(s.text, /[ﬀﬁﬂﬃﬄ]/, "ligatures given as their letters");
  assert.match(s.text, /Zebra/);
  // (a hyphenated break: the word's halves around a hyphen, nothing lost)
  assert.match(s.text, /-\s*\n?/, `a hyphen at a break: ${JSON.stringify(s.text.slice(-160))}`);
  // (double-click: the word, one block)
  await t.key("Escape", "Escape", 27);
  const o = await wordAt(t, "Toyota");
  await t.mouse((o.l + o.r) / 2, (o.t + o.b) / 2, 1);
  await t.mouse((o.l + o.r) / 2, (o.t + o.b) / 2, 2);
  await sleep(300);
  const d = await selected(t);
  assert.equal(d.text.trim(), "Toyota", "a double-click selects the word");
  assert.equal(d.blocks, 1, "the word one block");
  // (find: one mark a match)
  assert.equal((await wordAt(t, "efficient")).n, 3, "three matches, three marks");
  await w.stop();
});

test("an editor's selection over lines is marked whole on the pages, its range only: no word past its end (VS Code's selection)", async () => {
  // (a document of many pages, its source in lines as an editor wraps them: the selection on a late page)
  const words = "alpha beta gamma delta epsilon zeta theta kappa lambda sigma omega river stone cloud field light paper window garden".split(" ");
  let n = 7;
  const word = () => words[(n = (n * 31 + 11) % 9973) % words.length];
  const paras = Array.from({ length: 120 }, (_, k) => {
    const ws = Array.from({ length: 110 }, word);
    ws[0] = `p${k}`;
    const lines = [];
    for (let i = 0; i < ws.length; i += 12) lines.push(ws.slice(i, i + 12).join(" "));
    return lines.join("\n") + ".";
  });
  const text = doc(paras.join("\n\n"));
  const dir = realpathSync(project({ "main.tex": text }));
  const w = new Watch(dir, { args: ["--lsp"] });
  const lsp = (m) => {
    const b = JSON.stringify({ jsonrpc: "2.0", ...m });
    w.proc.stdin.write(`Content-Length: ${Buffer.byteLength(b)}\r\n\r\n${b}`);
  };
  const uri = `file://${dir}/main.tex`;
  lsp({ id: 1, method: "initialize", params: { processId: null, rootUri: `file://${dir}`, initializationOptions: { phitexCursor: true }, capabilities: {} } });
  lsp({ method: "initialized", params: {} });
  lsp({ method: "textDocument/didOpen", params: { textDocument: { uri, languageId: "latex", version: 1, text } } });
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 20`, "the pages", 240000);
  // (the build in and the tab joined: the selection made in the document as built, told to the tab)
  for (const end = Date.now() + 240000; !(w.out.includes(`"state":"ready"`) && w.out.includes("a browser joined")); await sleep(50)) if (Date.now() > end) throw new Error(`no build: ${w.out}`);
  // (three lines of the 100th paragraph, from inside a word of the first to just before a word of the third, the cursor there)
  const lines = text.split("\n");
  const L = lines.indexOf(paras[100].split("\n")[0]) + 1;
  const start = { line: L, character: 7 };
  const end = { line: L + 2, character: lines[L + 2].indexOf(" ") + 1 };
  lsp({ method: "phitex/cursor", params: { textDocument: { uri }, position: end, range: { start, end } } });
  // (its text, about a line and a half of the page's longer lines: two marks, a line each)
  await t.until(`$$(".mark.sel").length >= 2`, "the selection's lines marked", 20000);
  const m = await t.q(`({ sel: $$(".mark.sel").map((e) => e.parentElement.dataset.k + "@" + parseFloat(e.style.top).toFixed(1)), cursor: $$(".mark:not(.sel):not(.fnd):not(.seltext)").length })`);
  assert.equal(new Set(m.sel).size, m.sel.length, `one mark a line: ${JSON.stringify(m.sel)}`);
  assert.equal(m.sel.length, 2, `the selection's two lines: ${JSON.stringify(m.sel)}`);
  assert.equal(m.cursor, 0, "the word the selection's end stands before is not marked");
  // (the selection ended where it ended: its marks gone, the cursor's word marked)
  lsp({ method: "phitex/cursor", params: { textDocument: { uri }, position: end, range: { start: end, end } } });
  await t.until(`$$(".mark.sel").length === 0 && $$(".mark:not(.sel):not(.fnd):not(.seltext)").length === 1`, "the cursor's word alone");
  w.proc.kill();
});

test("the problems' kinds filter the list, the page's marks and the scrollbar's, kept for the document (item 1, kinds)", async () => {
  const fresh = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  const body = "{\\hsize=2cm \\noindent Incomprehensibilities characteristically.\\par}\n\nThen \\nosuchcommandhere here.";
  const { w, t } = await open({ "main.tex": doc(body) }, { at: fresh });
  await problems(t);
  await t.until(`!!$("#diags [data-kind='overfull']") && !!$("#diags [data-kind='error']")`, "the kinds' filters");
  await t.until(`$$(".slot .culprit.rule.overfull").length > 0`, "the overfull box's bar on the page");
  const marks0 = await t.q(`$$("#smarks i").length`);
  assert.ok(marks0 >= 2, `scrollbar marks: ${marks0}`);
  assert.match(await t.q(`$("#diags").innerText`), /Overfull/);
  await t.click("#diags [data-kind='overfull']");
  await t.until(`$("#diags [data-kind='overfull']")?.getAttribute("aria-pressed") === "false"`, "overfull off");
  assert.equal(await t.q(`$$(".slot .culprit.rule").length`), 0, "the bar gone from the page");
  assert.doesNotMatch(await t.q(`[...$$("#diags .phx-card, #diags li")].map((e) => e.innerText).join(" ")`), /Overfull/, "gone from the list");
  assert.ok((await t.q(`$$("#smarks i").length`)) < marks0, "fewer scrollbar marks");
  // (the filters are this document's, kept in the browser: not the user's phitex.toml, 98d9b0888)
  assert.match(await t.q(`JSON.stringify(Object.entries(localStorage).filter(([k]) => k.startsWith("phitex.kinds.hidden.")))`), /\\"overfull\\"/);
  assert.ok(!existsSync(join(fresh, ".config", "phitex", "phitex.toml")) || !/problems-hidden/.test(readFileSync(join(fresh, ".config", "phitex", "phitex.toml"), "utf8")), "not in phitex.toml");
  // (the same document reloaded: the choice held)
  await t.go(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0`, "the pages after a reload");
  await problems(t);
  await t.until(`$("#diags [data-kind='overfull']")?.getAttribute("aria-pressed") === "false"`, "overfull still off");
  await w.stop();
  // (another document: its own filters, every kind shown)
  const { w: w2, t: t2 } = await open({ "main.tex": doc(body + "\n\nOther.") }, { at: fresh });
  await problems(t2);
  await t2.until(`$("#diags [data-kind='overfull']")?.getAttribute("aria-pressed") === "true"`, "overfull shown in another document");
  await w2.stop();
});

test("LaTeX's warnings are problems: an undefined \\ref and \\cite are warnings of kind reference, underlined on the page, hidden by their kind's filter (item 16, warnings)", async () => {
  const fresh = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  // (an error too, so that the list has two kinds and offers the filters)
  const { w, t } = await open({ "main.tex": doc("See \\ref{nosuchlabel} here and \\cite{nosuchkey}.\n\nThen \\nosuchcommandhere here.") }, { at: fresh });
  await problems(t);
  await t.until(`!!$("#diags [data-kind='reference']") && !!$("#diags [data-kind='error']")`, "the reference kind's filter");
  const text = await t.q(`$("#diags").innerText`);
  assert.match(text, /Reference `nosuchlabel' on page 1 undefined/);
  assert.match(text, /Citation `nosuchkey' on page 1 undefined/);
  assert.match(text, /main\.tex:3/, "the warnings' line");
  assert.match(text, /References \d+/, "counted under the reference kind");
  await t.until(`$$(".slot .culprit.warning").length >= 2`, "the warnings' underlines on the page");
  await t.until(`$$(".slot .culprit.error").length >= 1`, "the error's underline");
  await t.click("#diags [data-kind='reference']");
  await t.until(`$("#diags [data-kind='reference']")?.getAttribute("aria-pressed") === "false"`, "reference off");
  await t.until(`$$(".slot .culprit.warning").length === 0`, "the warnings' underlines gone");
  assert.ok((await t.q(`$$(".slot .culprit.error").length`)) >= 1, "the error's underline stays");
  assert.doesNotMatch(await t.q(`[...$$("#diags .phx-card, #diags li")].map((e) => e.innerText).join(" ")`), /undefined on page/, "gone from the list");
  assert.match(await t.q(`JSON.stringify(Object.entries(localStorage).filter(([k]) => k.startsWith("phitex.kinds.hidden.")))`), /\\"reference\\"/, "kept for this document");
  // (the label defined: the warnings go, the underlines with them)
  await t.click("#diags [data-kind='reference']");
  w.write("main.tex", doc("See \\ref{lbl} here\\label{lbl} and \\cite{nosuchkey}.\n\nThen \\nosuchcommandhere here."));
  await t.until(`!/Reference \`nosuchlabel'/.test($("#diags").innerText) && /Citation \`nosuchkey'/.test($("#diags").innerText)`, "the reference's warning gone, the citation's kept");
  await w.stop();
});

test("a problem's card shows its place on the pages (item 2); which kinds have an underline (batch 3)", async () => {
  const filler = Array.from({ length: 12 }, (_, i) => `Paragraph ${i} ` + "words fill the page ".repeat(40)).join("\n\n");
  const { w, t } = await open({ "main.tex": doc(`${filler}\n\nLate \\nosuchcommand here.`) });
  await t.until(`+$("#pgn")?.textContent > 1`, "two pages");
  await problems(t);
  await t.until(`!!$("#diags .phx-card, #diags li")`, "the card");
  await t.q(`($("#stage").scrollTop = 0, 1)`);
  await sleep(500);
  await t.click("#diags .phx-card li, #diags li");
  await t.until(`+$("#pgin").value > 1`, "the error's page shown");
  await w.stop();
  // (each kind as a real build reports it: whether its place has an underline)
  const kinds = {
    "missing citation": doc("Cite \\cite{nosuchkey} here."),
    "undefined reference": doc("See \\ref{nosuchlabel} here."),
    "missing file": doc("Include \\input{nosuchfile} here."),
    "font fallback": doc("Shape {\\fontshape{sc}\\bfseries Bold small caps} here."),
    "unclosed brace": doc("Open \\textbf{never closed here.\n\nMore."),
    "undefined command": doc("Bad \\nosuchcommand here."),
  };
  const got = {};
  for (const [kind, text] of Object.entries(kinds)) {
    const { w, t } = await open({ "main.tex": text }, { pages: false });
    await t.until(`$("#diags")?.innerText.trim().length > 0 || +$("#pgn")?.textContent > 0`, `${kind}: built`, 120000);
    // (the underline comes once the page is laid out: waited for, not long)
    const underline = await t.until(`$$(".slot .culprit").length > 0`, `${kind}: an underline`, 8000).then(() => true, () => false);
    got[kind] = { underline, ...(await t.q(`({ pages: +$("#pgn")?.textContent, said: $("#diags").innerText.replace(/\\s+/g, " ").slice(0, 160) })`)) };
    await w.stop();
  }
  console.log("underlines by kind:", JSON.stringify(got, null, 1));
  // (a kind whose build gives no page cannot be underlined: a missing file
  // and an unclosed brace stop the job; their places are in the card)
  for (const kind of ["missing citation", "undefined reference", "font fallback", "undefined command"]) assert.ok(got[kind].underline, `${kind} is underlined`);
  assert.match(got["missing file"].said, /nosuchfile\.tex' not found/);
});

test("the tab's title says the state; Settings writes the user's file; What's new and the times show; Copy for an AI has the source (items 12, 15, 7, 3, 11)", async () => {
  const fresh = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  const good = doc("Hello."), bad = doc("Hello \\nosuch.");
  const { w, t } = await open({ "main.tex": good }, { at: fresh });
  await waitBuild(w, 1);
  await t.until(`/main\\.tex · Built/.test(document.title)`, "the title: built");
  // (an edit: the times' bars, first build and this edit)
  w.write("main.tex", doc("Hello there."));
  await waitBuild(w, 2);
  await t.until(`$("#st").innerText.startsWith("Built")`, "an edit's time, not called a first build");
  await t.click("#st");
  await t.until(`!!$("#m-time .tbars")`, "the times as bars");
  await t.key("Escape", "Escape", 27);
  // (an error: the title; its own Copy for an AI, its source line and nothing sent)
  await t.js(`(() => { window.__copied = null; Object.defineProperty(navigator, "clipboard", { value: { writeText: async (s) => void (window.__copied = s) }, configurable: true }); return 1; })()`);
  w.write("main.tex", bad);
  await waitBuild(w, 3);
  await t.until(`/1 error/.test(document.title)`, "the title: an error");
  await problems(t);
  await t.click("#diags .error .copyai, #diags .phx-error .copyai");
  const copied = await t.until(`window.__copied`, "copied");
  assert.match(copied, /Undefined control sequence/);
  assert.match(copied, /Hello \\nosuch/, "the source line");
  await t.key("Escape", "Escape", 27);
  // (the status names the first error; a click on it shows the problems, the error first, the timings under them)
  await t.until(`$("#diags") && $("#logs").hidden`, "the problems closed", 5000);
  assert.match(await t.q(`$("#sttext").textContent`), /^1 error · Undefined command \\nosuch, main\.tex:\d+$/, "the status names the error");
  await t.click("#sttext");
  await t.until(`!$("#logs").hidden && $("#m-time").hidden`, "a click on an error's status: the problems", 5000);
  assert.match(await t.q(`$("#diags .phx-card, #diags .diag").textContent`), /Undefined command \\nosuch/, "the error first");
  if (process.env.PHITEX_SHOTS) await t.shot(join(process.env.PHITEX_SHOTS, "watch-status-errors.png"));
  await t.click("#diags .timingsln");
  await t.until(`!$("#m-time").hidden`, "Build timings from the list's foot", 5000);
  await t.key("Escape", "Escape", 27);
  // (its time, "· 1.1 s", is a target of its own: the timings, not the problems)
  await t.until(`$("#logs").hidden && $("#m-time").hidden && /\\d/.test($("#stmore").textContent)`, "closed, the time beside the error", 5000);
  await t.click("#stmore");
  await t.until(`!$("#m-time").hidden && $("#logs").hidden`, "a click on an error's status's time: the timings", 5000);
  await t.key("Escape", "Escape", 27);
  w.write("main.tex", good);
  await waitBuild(w, 4);
  // (a clean build: the status's click, the timings)
  await t.until(`$("#sttext").textContent.startsWith("Built") || $("#sttext").textContent === "Up to date"`, "built clean", 10000);
  await t.click("#st");
  await t.until(`!$("#m-time").hidden && $("#logs").hidden`, "a click on a clean build's status: the timings", 5000);
  await t.key("Escape", "Escape", 27);
  // (warnings alone: the status names no problem ("Built · 40 ms"), so its click shows the timings it says, never the warnings)
  w.write("main.tex", doc("Hello, see \\ref{nosuchlabel}."));
  await waitBuild(w, 5);
  await t.until(`!$("#b-probs").hidden && $("#b-probs").classList.contains("warning")`, "the bar counts the warning", 10000);
  await t.until(`!/error/.test($("#sttext").textContent) && /^(Built|Up to date|Rebuilt)/.test($("#sttext").textContent)`, "a status naming no problem", 10000);
  await t.click("#st");
  await t.until(`!$("#m-time").hidden && $("#logs").hidden`, "a click on a status that names no problem, warnings or not: the timings", 5000);
  await t.key("Escape", "Escape", 27);
  w.write("main.tex", good);
  await waitBuild(w, 6);
  // (What's new: this version's entry, from the binary)
  await t.click("#b-more");
  await t.click("#x-tips");
  await t.until(`!$("#logview").hidden && /What's new in/.test($("#logview").innerText) && $("#logtext").textContent.trim().length > 0`, "the news");
  await t.key("Escape", "Escape", 27);
  // (Settings: the watch's switch, a choice and the panel's own, all written to the user's phitex.toml)
  await sleep(300);
  await t.click("#b-more");
  await t.click("#x-settings");
  await t.until(`!!$("#settings [data-section='Build']")`, "the settings");
  await t.click("#settings [data-id='follow'] [data-v='selection']");
  await t.click("#settings [data-section='Build']");
  await t.click("#settings [data-id='watch-write'] .switch");
  await t.click("#settings [data-section='Colours']");
  await t.click("#settings [data-id='dark-pdf'] [data-v='on']");
  await t.click("#settings [data-section='View']");
  const end = Date.now() + 5000;
  const toml = join(fresh, ".config", "phitex", "phitex.toml");
  const all = (x) => /watch-write = true/.test(x) && /follow = "selection"/.test(x) && /dark-pdf = "on"/.test(x);
  while (!(existsSync(toml) && all(readFileSync(toml, "utf8"))) && Date.now() < end) await sleep(50);
  const written = readFileSync(toml, "utf8");
  assert.match(written, /watch-write = true/);
  assert.match(written, /follow = "selection"/);
  assert.match(written, /dark-pdf = "on"/);
  await t.until(`$(".win").classList.contains("dark-pdf")`, "the dark pages applied");
  // (a project's setting is shown, never set from the page)
  await t.until(`!!$("#settings [data-id='w-engine'] .val") && !$("#settings [data-id='w-engine'] button, #settings [data-id='w-engine'] select")`, "the engine shown, not set");
  await w.stop();
  assert.equal(await t.until(`/not connected|Not connected/i.test(document.title) && document.title`, "the title: not connected").then((x) => /not connected/i.test(x)), true);
});

test("a double-click starts only the user's editor; a project's phitex.toml runs nothing (item 20)", async () => {
  const { chmodSync, writeFileSync, mkdirSync } = await import("node:fs");
  const run = async (toml, user) => {
    const fresh = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
    const marks = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-mark-"));
    const script = join(marks, "mark.sh");
    writeFileSync(script, `#!/bin/sh\ntouch "${marks}/ran"\n`);
    chmodSync(script, 0o755);
    const line = `editor = "${script} {file}"\n`;
    if (user) {
      mkdirSync(join(fresh, ".config", "phitex"), { recursive: true });
      writeFileSync(join(fresh, ".config", "phitex", "phitex.toml"), line);
    }
    const { w, t } = await open({ "main.tex": doc("Find Quokka here."), ...(toml ? { "phitex.toml": line } : {}) }, { at: fresh, env: { PHITEX_EDITOR: "", VISUAL: "", EDITOR: "" } });
    const a = await wordAt(t, "Quokka");
    await t.mouse((a.l + a.r) / 2, (a.t + a.b) / 2, 1);
    await t.mouse((a.l + a.r) / 2, (a.t + a.b) / 2, 2);
    await sleep(1500);
    await w.stop();
    return { ran: existsSync(join(marks, "ran")), out: w.out };
  };
  const p = await run(true, false);
  assert.equal(p.ran, false, "a project's editor ran");
  assert.match(p.out, /`editor` in a project's phitex\.toml is ignored/);
  assert.equal((await run(false, true)).ran, true, "the user's editor did not run");
});

test("a selection dragged across a link opens no window over it; the same link hovered with no button held still opens it (peek, selecting)", async () => {
  const { w, t } = await open({ "main.tex": doc(`\\section{One}\\label{s}\n\nSee Section~\\ref{s}. ${"Words around it. ".repeat(40)}`, "\\usepackage{hyperref}") });
  await waitBuild(w, 1);
  const at = await t.until(`(() => { for (const e of $$(".phx-text text")) { const s = e.textContent, i = s.indexOf("See Section 1"); if (i < 0) continue; const x = e.getExtentOfChar(i + 12), p = new DOMPoint(x.x + x.width / 2, x.y + x.height / 2).matrixTransform(e.getScreenCTM()); return [p.x, p.y]; } return null; })()`, "the reference on the page");
  const shown = () => t.q(`!!$(".peek:not([hidden])")`);
  // (no button: hovered, its window as before; then the pointer away, the window gone)
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0], y: at[1] });
  await t.until(`!!$(".peek:not([hidden])")`, "the link's window on a plain hover");
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 5, y: 300 });
  await t.until(`!$(".peek:not([hidden])")`, "the window gone with the pointer");
  // (pressed left of the link, dragged onto it and held there past the window's 350 ms)
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0] - 60, y: at[1] });
  await t.send("Input.dispatchMouseEvent", { type: "mousePressed", x: at[0] - 60, y: at[1], button: "left", buttons: 1, clickCount: 1 });
  for (let i = 1; i <= 6; i++) await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0] - 60 + i * 10, y: at[1], button: "left", buttons: 1 });
  await new Promise((r) => setTimeout(r, 800));
  assert.equal(await shown(), false, "a window opened over the selection being dragged");
  await t.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: at[0], y: at[1], button: "left", buttons: 0, clickCount: 1 });
  assert.ok((await t.q(`(R?.getSelection?.() ?? getSelection()).toString().length`)) > 0, "the drag selected text");
  // (pressed on the link itself, a window on its way: the press keeps it away)
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 5, y: 300 });
  await t.q(`(R?.getSelection?.() ?? getSelection()).removeAllRanges()`);
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0], y: at[1] });
  await t.send("Input.dispatchMouseEvent", { type: "mousePressed", x: at[0], y: at[1], button: "left", buttons: 1, clickCount: 1 });
  await new Promise((r) => setTimeout(r, 800));
  assert.equal(await shown(), false, "a press on the link still opened its window");
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0] + 30, y: at[1], button: "left", buttons: 1 });
  await t.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: at[0] + 30, y: at[1], button: "left", buttons: 0, clickCount: 1 });
  await w.stop();
});

test("a link's window zooms: Ctrl+wheel and a trackpad's pinch at the pointer, two fingers, its magnifiers; pinned, it keeps its place and zoom, dragged to pan (peek zoom)", async () => {
  const fig = "\\begin{figure}[t]\\centering\\fbox{\\parbox{0.8\\linewidth}{\\tiny tiny figure text \\par\\rule{2cm}{1cm}}}\\caption{A figure}\\label{f}\\end{figure}";
  const { w, t } = await open({ "main.tex": doc(`${fig}\n\nSee Figure~\\ref{f}. ${"Words around it. ".repeat(40)}`, "\\usepackage{hyperref}") });
  await waitBuild(w, 1);
  // (the reference's number, hovered: its window)
  const at = await t.until(`(() => { for (const e of $$(".phx-text text")) { const s = e.textContent, i = s.indexOf("See Figure 1"); if (i < 0) continue; const x = e.getExtentOfChar(i + 11), p = new DOMPoint(x.x + x.width / 2, x.y + x.height / 2).matrixTransform(e.getScreenCTM()); return [p.x, p.y]; } return null; })()`, "the reference on the page");
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0], y: at[1] });
  await t.until(`$(".peek:not([hidden]) .zl")?.textContent === "100%" && !$(".peek").classList.contains("wait")`, "the link's window, drawn, at 100%");
  const peek = (sel = ".peek:not([hidden])") =>
    t.q(`(() => { const el = $(${JSON.stringify(sel)}), pv = el.querySelector(".pv"), c = pv.querySelector("canvas"), v = pv.getBoundingClientRect(); const d = c.getContext("2d").getImageData(0, 0, c.width, c.height).data; let ink = 0; for (let i = 0; i < d.length; i += 16) if (d[i] + d[i + 1] + d[i + 2] < 450) ink++; return { z: el.querySelector(".zl").textContent, pv: [v.x, v.y, v.width, v.height], scroll: [pv.scrollLeft, pv.scrollTop], canvas: [parseFloat(c.style.left), parseFloat(c.style.top)], ink, vv: visualViewport.scale, pages: $("#viewer")?.style.cssText ?? "" }; })()`);
  let s = await peek();
  const pages = s.pages;
  assert.ok(s.ink > 20, "the window drawn");
  // (a mouse's notch with Ctrl: the window by a step of 25%, not the browser's page, not the pages)
  const wheel = (dy, x, y) => t.send("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: 0, deltaY: dy, modifiers: 2 });
  await wheel(-100, s.pv[0] + s.pv[2] / 2, s.pv[1] + s.pv[3] / 2);
  await sleep(150);
  s = await peek();
  assert.equal(s.z, "125%");
  assert.equal(s.vv, 1, "the browser's page not zoomed");
  assert.equal(s.pages, pages, "the pages' zoom not changed");
  // (pinned: where it was scrolled, drawn (a moved element loses its scroll: it was blank))
  const before = s.scroll;
  await t.click(".peek:not([hidden]) [data-pin]");
  await t.until(`!!$(".peek.pinned")`, "the pinned window");
  await sleep(200);
  s = await peek(".peek.pinned");
  assert.deepEqual(s.scroll, before, "pinned, its scroll kept");
  assert.ok(s.ink > 20, `pinned, drawn (${s.ink})`);
  assert.deepEqual(s.canvas, s.scroll, "its canvas over the part in view");
  // (a trackpad's pinch: small pixel deltas with Ctrl, in proportion)
  for (let i = 0; i < 20; i++) await wheel(-6, s.pv[0] + 40, s.pv[1] + 40);
  await sleep(100);
  s = await peek(".peek.pinned");
  assert.ok(Math.abs(parseInt(s.z) - 125 * Math.exp(1.2)) < 6, `pinched to ${s.z}`);
  // (the magnifiers: a step of 25% in and out; the level between them back to 100%; never below it)
  await t.click(".peek.pinned [data-zoom='0']");
  assert.equal((await peek(".peek.pinned")).z, "100%");
  await t.click(".peek.pinned [data-zoom='1']");
  await t.click(".peek.pinned [data-zoom='1']");
  assert.equal((await peek(".peek.pinned")).z, "156%");
  await t.click(".peek.pinned [data-zoom='-1']");
  assert.equal((await peek(".peek.pinned")).z, "125%");
  for (let i = 0; i < 6; i++) await t.click(".peek.pinned [data-zoom='-1']");
  assert.equal((await peek(".peek.pinned")).z, "100%", "never below 100%");
  // (two fingers spread on a touch screen: their distance's ratio)
  s = await peek(".peek.pinned");
  const [mx, my] = [s.pv[0] + s.pv[2] / 2, s.pv[1] + s.pv[3] / 2];
  const two = (d) => [{ x: mx - d, y: my, id: 1 }, { x: mx + d, y: my, id: 2 }];
  await t.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: two(20) });
  for (let d = 24; d <= 60; d += 4) await t.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: two(d) });
  await t.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  await sleep(150);
  s = await peek(".peek.pinned");
  assert.ok(Math.abs(parseInt(s.z) - 300) <= 10, `two fingers 40 to 120 px apart: ${s.z}`);
  assert.equal(s.vv, 1, "the browser's page not zoomed");
  // (zoomed, a drag pans it)
  const s0 = s.scroll;
  await t.drag(mx, my, mx + 60, my + 40);
  await sleep(150);
  s = await peek(".peek.pinned");
  assert.deepEqual([Math.round(s0[0] - s.scroll[0]), Math.round(s0[1] - s.scroll[1])], [60, 40], "dragged 60, 40: panned as much");
  assert.ok(s.ink > 20, "drawn where it panned to");
  assert.deepEqual(t.errors, []);
  await w.stop();
});

/** Text of `n` sentences, its words drawn from a fixed list by a seeded generator (every line its own: no two lines of the page alike). */
function prose(n, seed) {
  const words = "incremental typesetting rebuilds only what an edit touches dependency records which macros registers fonts node read change invalidates exactly readers hyphenation interword glue page builder decisions replayed deterministically output identical conventional sources nevertheless characteristically unpredictable implementations occasionally misrepresent responsibilities measure everything twice before believing anything column baseline justification typographical considerations notwithstanding experimental evaluation demonstrates substantially improved latency across representative workloads".split(" ");
  const rnd = (k) => ((seed = (seed * 1103515245 + 12345) % 2147483648), seed % k);
  return Array.from({ length: n }, (_, i) => {
    const ws = Array.from({ length: 12 + rnd(8) }, () => words[rnd(words.length)]);
    if (i % 3 === 0) ws.splice(3, 0, `\\emph{${words[rnd(words.length)]}}`);
    if (i % 3 === 1) ws.splice(4, 0, `$x_{${i}}^2 + \\alpha$`);
    if (i % 4 === 2) ws.splice(2, 0, `${words[rnd(words.length)]}~\\cite{k}`);
    return ws.join(" ") + ".";
  }).join("\n");
}

test("a note made in one column of a two-column paper is drawn in that column, as selected, its handles at its ends, after a reload too; a handle dragged past its line keeps to the column; pins numbered as the list (notes in two columns)", async () => {
  const { execFileSync } = await import("node:child_process");
  const at = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  execFileSync(process.env.PHITEX_BIN ?? "phitex", ["config", "experimental-review", "on"], { env: { ...process.env, HOME: at, XDG_CONFIG_HOME: join(at, ".config") } });
  // (a paragraph with a footnote, a float between it and the next, the column
  // full: the selection's bytes hold the footnote's and the float's text, set
  // at the column's foot and atop the other column)
  const body = `${prose(14, 3)}\n\n${prose(9, 5)}\\footnote{Footnote text typeset at the foot of the column.}\n\\begin{figure}[t]\\centering\\fbox{Figure}\\caption{A caption typeset where the float lands.}\\end{figure}\n\n${prose(9, 7)}\n\n${prose(40, 11)}\n\\begin{thebibliography}{1}\\bibitem{k} D. Knuth. 1984.\\end{thebibliography}`;
  // (the project its own repository, its file committed, as the review's other tests: the
  // review's baseline is then its own, nothing waiting, wherever the temporary folder is. In
  // an untracked folder of another repository, a worktree's, the baseline was that one's index,
  // the whole file a new file waiting for review: its mark lay over the note's, and the click
  // after the reload selected that change, not the note)
  const dir = project({ "main.tex": `\\documentclass[twocolumn]{article}\n\\begin{document}\n${body}\n\\end{document}\n` });
  git(dir, "init", "-q");
  git(dir, "add", ".");
  git(dir, "commit", "-qm", "one");
  const w = new Watch(dir, { home: at });
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page", 240000);
  await t.send("Emulation.setDeviceMetricsOverride", { width: 1400, height: 1700, deviceScaleFactor: 1, mobile: false });
  // (the pages' layout at rest: the first page's box the same for 400 ms. A
  // resize, or the review's side opening, fits the pages to the narrower stage
  // a moment later; a place measured before it is not where the page is
  // after, and a press there falls on the text, not on a handle)
  const settled = async () => {
    let last = null, same = 0;
    for (const end = Date.now() + 20000; same < 2; await sleep(200)) {
      assert.ok(Date.now() < end, "the pages' layout at rest");
      const now = await t.q(`(() => { const b = $(".slot")?.getBoundingClientRect(); return b ? [b.left, b.top, b.width, b.height].map(Math.round).join() : null; })()`);
      same = now && now === last ? same + 1 : 0;
      last = now;
    }
  };
  // (the first page's text layer filled and shown: a layer is filled a page
  // a frame once the view rests (text.ts), and the page drawn again (the
  // build's next pass) or a zoom's end (the pages fitted to the resize)
  // holds it out of the layout (display: none) until then. A person's press
  // fills it; a place read from it before then was none, or every line's
  // box at 0, 0)
  const ready = `(() => { const l = $(".slot")?.querySelector(".phx-text"); return !!l && !l.matches(".zooming *, [data-pending], [data-hold]"); })()`;
  // (the first build in and good: a failed one says why, the watch's output printed)
  await waitBuild(w, 1);
  assert.match(w.out, /^ok:\s+1\s/m, "the first build has no error");
  await t.until(`${ready} && $(".slot").querySelectorAll("text").length > 50`, "the first page's text");
  await settled();
  // (places on the first page as fractions of it: the review's side opening
  // narrows the pages; `F` maps a screen box to them)
  const F = `const S = $(".slot").getBoundingClientRect(); const F = (b) => [(b.left - S.left) / S.width, (b.right - S.left) / S.width, (b.top - S.top) / S.height, (b.bottom - S.top) / S.height];`;
  // (a line of its text: `col` "L" or "R", the `li`th from the top, its `ci`th
  // character (from the end if negative): the screen point at its left edge or
  // right, `f` the same as a fraction of the page; `mid` where the right column starts)
  const line = (col, li, ci, right = false) =>
    t.until(`${ready} && (() => { $(".slot").scrollIntoView({ block: "start" }); ${F} const all = [...$(".slot").querySelectorAll("text")].filter((x) => x.textContent.length > 30).map((x) => [x, x.getBoundingClientRect()]); const mid = Math.min(...all.map(([, b]) => b.left).filter((l) => l > S.left + S.width / 2)); const ls = all.filter(([, b]) => (${JSON.stringify(col)} === "L") === (b.left < mid)).sort((a, b) => a[1].top - b[1].top); const [x] = ls.at(${li}) ?? []; if (!x) return null; const n = x.textContent.length, off = ${ci} < 0 ? n + ${ci} : ${ci}; const r = document.createRange(); r.setStart(x.firstChild, off); r.setEnd(x.firstChild, off + 1); const b = r.getBoundingClientRect(); const px = ${right} ? b.right - 1 : b.left + 1, py = (b.top + b.bottom) / 2; return { x: px, y: py, f: [(px - S.left) / S.width, (py - S.top) / S.height], mid: (mid - S.left) / S.width, hyphen: x.textContent.trimEnd().endsWith("-") }; })()`, `line ${li} of the ${col === "L" ? "left" : "right"} column`);
  // (from the paragraph with the footnote to the one after the float, all in the left column)
  const first = await line("L", 18, 4), last = await line("L", 30, -5, true);
  assert.ok(first && last && last.y > first.y, "the lines are there");
  const mid = first.mid;
  await t.drag(first.x, first.y, last.x, last.y);
  await sleep(400);
  const blocks = await t.q(`(() => { ${F} return $$(".mark.seltext").map((m) => F(m.getBoundingClientRect())); })()`);
  assert.ok(blocks.length >= 10 && blocks.every(([, r]) => r < mid), `the selection in the left column (it starts at ${mid}): ${JSON.stringify(blocks)}`);
  await t.until(`$(".rv-pop [data-k='note']")`, "the note's button");
  await t.click(".rv-pop [data-k='note']");
  await t.until(`$(".rv-compose textarea")`, "the note's box");
  await t.q(`(() => { const a = $(".rv-compose textarea"); a.value = "Two columns"; a.dispatchEvent(new Event("input", { bubbles: true })); return 1; })()`);
  await t.click(".rv-compose [data-save]");
  const marks = () =>
    t.until(`(() => { ${F} const ms = $$(".slot .rv.n-note:not(.rv-pin):not(.rv-h)").map((m) => F(m.getBoundingClientRect())); const hs = $$(".slot .rv-h").map((h) => { const b = h.getBoundingClientRect(), f = F(b); return { end: h.classList.contains("end"), x: (f[0] + f[1]) / 2, top: f[2], bottom: f[3], sx: b.left + b.width / 2, sy: (b.top + b.bottom) / 2, on: b.top >= 0 && b.bottom <= innerHeight }; }); return ms.length && hs.length === 2 ? { ms, hs } : null; })()`, "the note's marks and its two handles");
  const top = Math.min(...blocks.map((b) => b[2])), bottom = Math.max(...blocks.map((b) => b[3]));
  const rows = (bs) => new Set(bs.map((b) => Math.round((b[2] + b[3]) * 200))).size;
  const near = (h, p) => Math.abs(h.x - p.f[0]) < 0.008 && h.top <= p.f[1] && h.bottom >= p.f[1];
  const check = async (what) => {
    const { ms, hs } = await marks();
    // (every mark in the left column, between the selection's first and last
    // lines: not the footnote's text at the column's foot, nor the float's in
    // the right column, nor a bar across both columns)
    assert.ok(ms.every(([, r, mt, mb]) => r < mid && mt >= top - 0.004 && mb <= bottom + 0.004), `${what}: the marks where the selection was (${top}-${bottom}, left of ${mid}): ${JSON.stringify(ms)}`);
    assert.ok(Math.abs(rows(ms) - rows(blocks)) <= 2, `${what}: a mark a selected line (${rows(ms)} rows, the selection ${rows(blocks)})`);
    const s = hs.find((h) => !h.end), e = hs.find((h) => h.end);
    assert.ok(near(s, first), `${what}: the start handle at the first character: ${JSON.stringify(s)} vs ${JSON.stringify(first.f)}`);
    assert.ok(near(e, last), `${what}: the end handle at the last character: ${JSON.stringify(e)} vs ${JSON.stringify(last.f)}`);
    assert.ok(s.on && e.on, `${what}: both handles on screen`);
    return e;
  };
  await settled();
  await check("saved");
  const notes = JSON.parse(w.read(".phitex/notes.json"));
  const note = (notes.notes ?? notes).find((n) => n.thread?.[0]?.text === "Two columns");
  assert.doesNotMatch(note.anchor.quote, /^\s/, "the anchor starts at the first character selected");
  // (a reload: the note drawn again from its anchor alone, selected by a click on its mark)
  await t.go(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0 && $$(".slot .rv.n-note").length > 0`, "the note's marks after a reload", 120000);
  await sleep(800);
  await line("L", 0, 0);
  const m = await t.q(`(() => { const b = $(".slot .rv.n-note:not(.rv-pin)").getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; })()`);
  await t.mouse(m[0], m[1]);
  // (the note selected opens the review's side: the pages fitted again)
  await settled();
  await check("after a reload");
  // (the end handle dragged two lines down, past its line's end into the gap
  // between the columns: the note ends on that line, in the left column)
  const to = await line("L", 32, -1, true);
  const gap = await t.q(`(() => { const S = $(".slot").getBoundingClientRect(); return S.left + ${mid} * S.width - 3; })()`);
  // (the handle where it is now, after line()'s scroll)
  const e = await t.q(`(() => { const b = $(".slot .rv-h.end").getBoundingClientRect(); return { sx: b.left + b.width / 2, sy: (b.top + b.bottom) / 2 }; })()`);
  await t.drag(e.sx, e.sy, gap, to.y, 16);
  for (const end = Date.now() + 20000; ; await sleep(100)) {
    const n = JSON.parse(w.read(".phitex/notes.json"));
    if ((n.notes ?? n).find((x) => x.id === note.id).anchor.end > note.anchor.end) break;
    assert.ok(Date.now() < end, "the note's end moved");
  }
  await sleep(800);
  const { ms, hs } = await marks();
  const moved = hs.find((h) => h.end);
  // (snapped to its word's end: a word a break hyphenated ends on the next line)
  const below = await line("L", 33, 0);
  const on = to.hyphen ? below : to;
  assert.ok(moved.x < mid && moved.top <= on.f[1] && moved.bottom >= on.f[1], `the end on the line it was let go beside (its word's end), in the left column: ${JSON.stringify(moved)} vs ${JSON.stringify(on.f)} (hyphenated: ${to.hyphen})`);
  assert.ok(ms.every(([, r]) => r < mid), `the marks still in the left column: ${JSON.stringify(ms)}`);
  // (two notes more, written after it: one in the right column, one above it;
  // the pins number them as they come in the pages, as the list does, not
  // by their posts (each had one: every pin said 1))
  for (const [a, b, text] of [[["R", 4, 2], ["R", 6, -3, true], "Right"], [["L", 3, 2], ["L", 5, -3, true], "Above"]]) {
    await settled();
    const p = await line(...a), q = await line(...b);
    await t.drag(p.x, p.y, q.x, q.y);
    await t.until(`$(".rv-pop [data-k='note']")`, "the note's button");
    await t.click(".rv-pop [data-k='note']");
    await t.until(`$(".rv-compose textarea")`, "the note's box");
    await t.q(`(() => { const a = $(".rv-compose textarea"); a.value = ${JSON.stringify(text)}; a.dispatchEvent(new Event("input", { bubbles: true })); return 1; })()`);
    await t.click(".rv-compose [data-save]");
    await t.until(`$$(".slot .rv-pin").length === ${text === "Right" ? 2 : 3}`, `${text}'s pin`);
  }
  await sleep(500);
  const all = JSON.parse(w.read(".phitex/notes.json"));
  const id = (text) => (all.notes ?? all).find((n) => n.thread?.[0]?.text === text).id;
  const pins = await t.q(`Object.fromEntries($$(".slot .rv-pin").map((p) => [p.dataset.id, p.textContent]))`);
  assert.deepEqual([pins[id("Above")], pins[id("Two columns")], pins[id("Right")]], ["1", "2", "3"], `the pins in reading order: ${JSON.stringify(pins)}`);
  const cards = await t.q(`$$(".rside .card.note").map((c) => [c.dataset.id, c.querySelector(".num")?.textContent])`);
  assert.deepEqual(cards, [[id("Above"), "1"], [id("Two columns"), "2"], [id("Right"), "3"]], "the list in the same order, the same numbers");
  assert.deepEqual(t.errors, []);
  await w.stop();
});

test("a note made inside an agent's pending change: a click on the note's own mark selects the note, a click elsewhere in the change the change (the smaller mark wins)", async () => {
  const { execFileSync } = await import("node:child_process");
  const at = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  execFileSync(process.env.PHITEX_BIN ?? "phitex", ["config", "experimental-review", "on"], { env: { ...process.env, HOME: at, XDG_CONFIG_HOME: join(at, ".config") } });
  const kept = `Alpha paragraph stays as it is.\n\n${prose(6, 21)}`;
  const added = "The agent added this paragraph with its words long enough to hold a note inside them, and many more words after the note so that the change goes on well past it, over the next lines of the page as well.";
  // (the project in git before the watch: its index the review's baseline)
  const dir = project({ "main.tex": doc(kept) });
  git(dir, "init", "-q");
  git(dir, "add", ".");
  git(dir, "commit", "-qm", "one");
  const w = new Watch(dir, { home: at });
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page", 240000);
  await waitBuild(w, 1);
  // (the agent's edit: a paragraph added, a change waiting for review)
  w.write("main.tex", doc(kept.replace("\n\n", `\n\n${added}\n\n`)));
  await t.until(`$$(".slot .rv.h-add").length > 1`, "the change marked on the pages", 120000);
  // (a note on two words inside the change, "long enough", selected on the page)
  const words = await t.until(`(() => { for (const x of $$(".slot .phx-text text")) { const i = x.textContent.indexOf("long enough"); if (i < 0 || !x.firstChild) continue; x.scrollIntoView({ block: "center" }); const r = document.createRange(); r.setStart(x.firstChild, i); r.setEnd(x.firstChild, i + 11); const b = r.getBoundingClientRect(); return b.width ? [b.left + 1, b.right - 1, (b.top + b.bottom) / 2] : null; } return null; })()`, "the words to note");
  await t.drag(words[0], words[2], words[1], words[2]);
  await t.until(`$(".rv-pop [data-k='note']")`, "the note's button");
  await t.click(".rv-pop [data-k='note']");
  await t.until(`$(".rv-compose textarea")`, "the note's box");
  await t.q(`(() => { const a = $(".rv-compose textarea"); a.value = "Inside the change"; a.dispatchEvent(new Event("input", { bubbles: true })); return 1; })()`);
  await t.click(".rv-compose [data-save]");
  await t.until(`$$(".slot .rv.n-note:not(.rv-pin)").length > 0`, "the note's mark", 30000);
  const notes = JSON.parse(w.read(".phitex/notes.json"));
  const note = (notes.notes ?? notes).find((n) => n.thread?.[0]?.text === "Inside the change");
  assert.ok(note, "the note saved");
  // (a place on the pages at rest: the review's side opening fits the pages again, the marks drawn again there)
  const rest = async (expr, what) => {
    let last = "";
    for (const end = Date.now() + 15000; ; await sleep(200)) {
      const now = await t.q(expr);
      if (now && now === last) return JSON.parse(now);
      assert.ok(Date.now() < end, `${what} at rest`);
      last = now;
    }
  };
  const onNote = `(() => { const m = $(".slot .rv.n-note:not(.rv-pin)"); if (!m) return ""; const b = m.getBoundingClientRect(); return JSON.stringify([b.left + b.width / 2, b.top + b.height / 2]); })()`;
  // (the change's mark on a line the note is not on)
  const onChange = `(() => { const ns = $$(".slot .rv.n-note").map((m) => m.getBoundingClientRect()); const m = $$(".slot .rv.h-add").map((m) => m.getBoundingClientRect()).find((b) => b.width > 40 && ns.every((n) => n.bottom < b.top || n.top > b.bottom)); return m ? JSON.stringify([m.right - 6, m.top + m.height / 2]) : ""; })()`;
  // (the note's mark lies on the change's)
  assert.ok(await t.q(`(() => { const n = $(".slot .rv.n-note:not(.rv-pin)").getBoundingClientRect(); return $$(".slot .rv.h-add").some((m) => { const b = m.getBoundingClientRect(); return b.left <= n.left + 1 && b.right >= n.right - 1 && b.top <= n.top + 1 && b.bottom >= n.bottom - 1; }); })()`), "the note's mark inside the change's");
  const selected = `$$(".slot .rv.on").map((m) => m.dataset.id).filter((v, i, a) => a.indexOf(v) === i)`;
  const is = (want) => `(() => { const s = ${selected}; return s.length === 1 && (${JSON.stringify(want)} === null ? s[0] !== ${JSON.stringify(note.id)} && $$(".slot .rv.h-add.on").length > 0 : s[0] === ${JSON.stringify(want)}); })()`;
  const fail = (e) => t.q(selected).then((s) => Promise.reject(new Error(`${e.message}: selected ${JSON.stringify(s)}`)));
  const n = await rest(onNote, "the note's mark");
  await t.mouse(n[0], n[1]);
  await t.until(is(note.id), "a click on the note's mark selects the note", 10000).catch(fail);
  const c = await rest(onChange, "a mark of the change away from the note");
  await t.mouse(c[0], c[1]);
  await t.until(is(null), "a click elsewhere in the change selects the change", 10000).catch(fail);
  // (and back: the note again, from inside the change)
  const n2 = await rest(onNote, "the note's mark");
  await t.mouse(n2[0], n2[1]);
  await t.until(is(note.id), "the note selected again", 10000).catch(fail);
  assert.deepEqual(t.errors, []);
  await w.stop();
});

/** A right-click at (x, y): the browser's contextmenu event there. */
async function rightClick(t, x, y) {
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  await t.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "right", clickCount: 1 });
  await t.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "right", clickCount: 1 });
}

/** The screen point of the first character `ch` the pages' text layer has, or null (a page's expression). */
const charAt = (ch, inLine = "") =>
  `(() => { for (const x of $$(".slot .phx-text text")) { const i = x.textContent.indexOf(${JSON.stringify(ch)}); if (i < 0 || !x.firstChild || !x.textContent.includes(${JSON.stringify(inLine)})) continue; const r = document.createRange(); r.setStart(x.firstChild, i); r.setEnd(x.firstChild, i + 1); const b = r.getBoundingClientRect(); if (b.width) return [b.left + b.width / 2, b.top + b.height / 2]; } return null; })()`;

test("Compare: an added run ending in a control space (e.g.\\ ) builds the diff's pages (it shipped none); closed, the diff stays; deleted text the pages leave out has its card on hover, pinned by a click; a right-click on a change shows it in the list (diff, no page; caret card; its menu)", async () => {
  const before = doc("Lost your address? Find it again as in Lab~1 (\\texttt{ifconfig} in the console).\n\n\\begin{tabular}{ll}\nPort & 8080 \\\\\nHost & alpha \\\\\n\\end{tabular}\n\n\\begin{figure}[h]\\centering\\rule{2cm}{1cm}\\caption{The old set-up.}\\end{figure}\n\nThe old words that go away now.\n\nA paragraph that stays as it is.");
  const after = doc("Start it again with the address, e.g.\\ \\texttt{bank 10.0.0.1}. Then find the address.\n\n\\begin{tabular}{ll}\nPort & 8443 \\\\\nHost & beta \\\\\n\\end{tabular}\n\n\\begin{figure}[h]\\centering\\rule{3cm}{1cm}\\caption{The new set-up.}\\end{figure}\n\nThe old words now.\n\nA paragraph that stays as it is.");
  const dir = project({ "main.tex": before });
  git(dir, "init", "-q");
  git(dir, "add", ".");
  git(dir, "commit", "-qm", "one");
  const w = new Watch(dir, { home });
  w.write("main.tex", after);
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0 && document.title.endsWith("· Built")`, "the pages", 240000);
  if (await t.q(`!!$(".tip [data-t=skip]") && !$(".tip").hidden`)) await t.click(".tip [data-t=skip]");
  await t.click("#b-changes");
  await t.until(`!$(".chg-pop").hidden`, "the popover");
  await t.click("#chg-start");
  await t.until(`$$(".phx-commits .row[data-i]").length > 0`, "the commits");
  await t.click(".phx-commits .row[data-i='0']");
  // (the strip "the last complete render" never up, not for a frame: the diff's pages shown before its first build ends)
  await t.q(`(() => { globalThis.__stale = 0; new MutationObserver(() => $("#stage").classList.contains("stale") && globalThis.__stale++).observe($("#stage"), { attributes: true, attributeFilter: ["class"] }); return 1; })()`);
  await t.click(".phx-commits .row:not([data-i]):not(.skel)");
  await t.until(`/^\\d+ changes$/.test($(".chg-pop .foot [aria-live]")?.textContent ?? "")`, "the diff's changes", 120000);
  // (the diff's pages made: its PDF, no "last complete render" over the current ones)
  await t.until(`fetch(new URL("diff.pdf", location.href)).then((r) => r.ok)`, "the diff's PDF made", 120000);
  await sleep(1500);
  assert.equal(await t.q(`$("#stage").classList.contains("stale")`), false, "the diff's pages shown, not the last complete render");
  assert.equal(await t.q(`globalThis.__stale`), 0, "no 'last complete render' strip at any time, not even a flash");
  // (Caret only: the deleted words leave a caret; the popover closed (Esc), the diff stays)
  if (!(await t.q(`$("#chg-look").offsetHeight > 0`))) await t.click("#chg-gear");
  await t.click(`#chg-look [data-look="del"][data-v="caret"]`);
  await t.until(`fetch(new URL("diff.tex", location.href)).then((r) => r.text()).then((x) => /scriptstyle\\\\wedge/.test(x))`, "the caret look", 60000);
  // (the diff's downloads named after the document, as its PDF: no title here, the main file's job)
  const named = (f) => t.q(`fetch(new URL("${f}", location.href)).then((r) => r.headers.get("content-disposition"))`);
  assert.match(await named("diff.pdf"), /filename\*=UTF-8''main%20%28changes%29\.pdf$/);
  assert.match(await named("diff.tex"), /filename\*=UTF-8''main%20%28changes%29\.tex$/);
  assert.match(await named("doc.pdf"), /filename\*=UTF-8''main%20%28changes%29\.pdf$/, "the diff's pages shown: doc.pdf is the diff's");
  await t.key("Escape", "Escape", 27);
  await t.until(`$(".chg-pop").hidden && $("#b-changes").getAttribute("aria-pressed") === "true"`, "closed, the diff kept", 5000);
  const caret = await t.until(charAt("∧", "old words"), "the deleted words' caret on the page", 60000).catch(() => null);
  assert.ok(caret, "the caret's glyph in the text layer");
  // (hovered: after the dwell, the card says what was deleted, struck in the deletion's colour)
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: caret[0], y: caret[1] });
  await t.until(`!!$(".blcard.delcard") && !$(".blcard.delcard").hidden`, "the deleted text's card", 10000);
  const card = await t.q(`({ text: $(".blcard.delcard .dtx").textContent, deco: getComputedStyle($(".blcard.delcard .dtx")).textDecorationLine })`);
  assert.match(card.text, /that go away/, JSON.stringify(card));
  assert.equal(card.deco, "line-through");
  if (process.env.PHITEX_SHOTS) await t.shot(join(process.env.PHITEX_SHOTS, "watch-deleted-card-light.png"));
  // (clicked: pinned, the pointer gone; Esc lets it go)
  await t.mouse(caret[0], caret[1]);
  await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 5, y: 300 });
  await sleep(400);
  assert.equal(await t.q(`$(".blcard.delcard").hidden`), false, "pinned by a click");
  await t.key("Escape", "Escape", 27);
  await t.until(`$(".blcard.delcard").hidden`, "Esc: the card gone", 5000);
  // (a right-click on the change: its menu, Show in the list and Go to source; Esc closes it; Show in the list opens the popover at it)
  await rightClick(t, caret[0], caret[1]);
  await t.until(`!!$(".phx-ctx")`, "the menu", 5000);
  assert.deepEqual(await t.q(`$$(".phx-ctx button").map((b) => b.textContent)`), ["Show in the list", "Go to source"]);
  await t.key("ArrowDown", "ArrowDown", 40);
  assert.equal(await t.q(`$(".phx-ctx").getRootNode().activeElement?.textContent`), "Go to source", "↓ moves in it");
  await t.key("Escape", "Escape", 27);
  await t.until(`!$(".phx-ctx")`, "Esc closes the menu", 5000);
  await rightClick(t, caret[0], caret[1]);
  await t.until(`!!$(".phx-ctx")`, "the menu again", 5000);
  await t.click(".phx-ctx button");
  await t.until(`!$(".chg-pop").hidden && !!$(".chg-pop .citem.cur") && /that go away/.test($(".chg-pop .citem.cur").textContent)`, "Show in the list: the popover at the change", 5000);
  assert.deepEqual(t.errors, []);
  await w.stop();
});

test("the review: a right-click on an agent's change accepts or rejects it as its card's buttons do; Esc closes the review's side, a note's words kept (review menu, Esc)", async () => {
  const { execFileSync } = await import("node:child_process");
  const at = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  execFileSync(process.env.PHITEX_BIN ?? "phitex", ["config", "experimental-review", "on"], { env: { ...process.env, HOME: at, XDG_CONFIG_HOME: join(at, ".config") } });
  const filler = Array.from({ length: 30 }, (_, i) => `Filler paragraph ${i} keeps the two changes apart, so each is a change of its own.\n\n`).join("");
  const text = (a, b) => doc(`Alpha ${a} gamma is the first sentence.\n\n${filler}Delta ${b} is the last one.`);
  // (the project in git before the watch: its index the review's baseline)
  const dir = project({ "main.tex": text("beta", "epsilon zeta") });
  git(dir, "init", "-q");
  git(dir, "add", ".");
  git(dir, "commit", "-qm", "one");
  const w = new Watch(dir, { home: at });
  const t = await browser.tab(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page", 240000);
  await waitBuild(w, 1);
  // (the agent's edits: a word replaced, words deleted)
  w.write("main.tex", text("brandnew", "zeta"));
  await t.until(`$$(".slot .rv.h-add").length > 0 && $$(".slot .rv.h-del").length > 0`, "the changes marked on the pages", 120000);
  await t.click("#b-review");
  await t.until(`!!$('.rside [data-tab="changes"]')`, "the review's side", 5000);
  await t.click('.rside [data-tab="changes"]');
  await t.until(`$$(".rside .card.hunk").length === 2`, "two changes listed", 10000).catch(async (e) => { throw new Error(`${e.message}: ${await t.q(`JSON.stringify({ cards: $$(".rside .card").map((c) => c.className), side: $(".rside")?.innerText.slice(0, 600) })`)}`); });
  // (a mark's place once the pages are at rest: the review's side opening fits them to the narrower stage a moment
  // later, its marks drawn again there; the same box twice 200 ms apart)
  const mark = async (cls) => {
    let last = "";
    for (const end = Date.now() + 10000; ; await sleep(200)) {
      const now = await t.q(`(() => { const m = $(".slot .rv.${cls}"); if (!m) return ""; m.scrollIntoView({ block: "center" }); const b = m.getBoundingClientRect(); return JSON.stringify([b.left + Math.min(4, b.width / 2), b.top + b.height / 2]); })()`);
      if (now && now === last) return JSON.parse(now);
      assert.ok(Date.now() < end, `the ${cls} mark at rest`);
      last = now;
    }
  };
  // (a right-click on the new word: Accept, Reject, Show in the list, Go to source; Accept as the card's button)
  // (the mark itself under the point, as a person sees it: nothing over it, a feature tip's card included, which keeps
  // clear of the pages)
  const bare = async ([x, y]) => {
    const over = await t.q(`(() => { const e = $("#stage").getRootNode().elementFromPoint(${x}, ${y}); return e?.closest(".slot") ? "" : e ? e.tagName + "." + (e.className?.baseVal ?? e.className) : "nothing"; })()`);
    assert.equal(over, "", `the mark at ${x}, ${y} under the pointer, not covered`);
    // (a tip up: floating, as a popover, never over the mark: in the margin beside the pages, else one line over the page's top margin)
    assert.ok(await t.q(`(() => { const t = $("#tip"); if (t.hidden) return true; const a = t.getBoundingClientRect(); return !(a.left < ${x} && a.right > ${x} && a.top < ${y} && a.bottom > ${y}); })()`), "a tip up is not over the mark");
  };
  const add = await mark("h-add");
  await bare(add);
  await rightClick(t, add[0], add[1]);
  await t.until(`!!$(".phx-ctx")`, "the menu", 5000);
  assert.deepEqual(await t.q(`$$(".phx-ctx button").map((b) => b.textContent)`), ["Accept", "Reject", "Show in the list", "Go to source"]);
  if (process.env.PHITEX_SHOTS) await t.shot(join(process.env.PHITEX_SHOTS, "watch-review-menu-light.png"));
  await t.click(".phx-ctx button.accept");
  await t.until(`$$(".rside .card.hunk").length === 1 && !$$(".slot .rv.h-add").length`, "accepted: its card and its mark gone", 30000);
  assert.match(w.read("main.tex"), /brandnew/, "accepted: the file keeps the agent's word");
  // (a right-click on the deletion's caret: Reject, the file gets the words back)
  const del = await mark("h-del");
  await bare(del);
  await rightClick(t, del[0], del[1]);
  await t.until(`!!$(".phx-ctx")`, "the menu", 5000);
  await t.click(".phx-ctx button.reject");
  await t.until(`!$$(".rside .card.hunk").length`, "rejected: no change left", 30000);
  for (const end = Date.now() + 20000; !/epsilon zeta/.test(w.read("main.tex")); await sleep(100)) assert.ok(Date.now() < end, "rejected: the deleted words back in the file");
  await t.until(`$$(".slot .phx-text text").some((x) => /epsilon/.test(x.textContent))`, "the pages again with the words", 60000);
  // (Esc closes the review's side; in a note's box Esc lets go of the focus, the words kept)
  await t.click(`.rside [data-tab="notes"]`);
  await t.key("Escape", "Escape", 27);
  await t.until(`!$(".win").classList.contains("review-on")`, "Esc closes the review's side", 5000);
  assert.deepEqual(t.errors, []);
  await w.stop();
});

test("the opening's sheet is whole in the pages' visible box and centred in it: with the contents' column open, after the window is resized, with the column closed and opened while it plays (the user: the opening off centre or clipped beside the contents, on Overleaf and in VS Code)", async () => {
  const sections = Array.from({ length: 3 }, (_, i) => `\\section{Part ${i + 1}}\nSome words of part ${i + 1}.\n\\newpage`).join("\n");
  const { w, t } = await open({ "main.tex": doc(sections, "\\usepackage{hyperref}\n") });
  await waitBuild(w, 1);
  await t.send("Emulation.setDeviceMetricsOverride", { width: 1300, height: 850, deviceScaleFactor: 1, mobile: false });
  // (the contents' column open, its outline in)
  if (!(await t.q(`$(".win").classList.contains("side-on")`))) await t.click("#b-side");
  await t.until(`$("#side").offsetWidth > 100 && /Part 3/.test($("#side").textContent)`, "the contents beside the pages", 30000);
  // (the opening kept up: a clean rebuild asked with the watch gone, so no page ends it)
  await w.stop();
  await t.until(`$("#stage").classList.contains("offline")`, "the watch lost");
  await t.q(`($("#b-rec").click(), $("#r-clean").click())`);
  await t.until(`!$("#opening").hidden`, "the opening up", 5000);
  // (the sheet's box against the stage's client box, once its easing is over: whole in it, centred across it, clear of the column)
  const fits = async (what) => {
    const q = `(() => {
      const st = $("#stage"), s = st.getBoundingClientRect(), o = $("#opening").getBoundingClientRect(), c = $("#side").getBoundingClientRect();
      const v = { l: s.left + st.clientLeft, t: s.top + st.clientTop, r: s.left + st.clientLeft + st.clientWidth, b: s.top + st.clientTop + st.clientHeight };
      return { inside: o.left >= v.l - 1 && o.top >= v.t - 1 && o.right <= v.r + 1 && o.bottom <= v.b + 1, centred: Math.abs((o.left + o.right) / 2 - (v.l + v.r) / 2) <= 1,
        clear: !$("#side").offsetWidth || o.left >= c.right - 1, shown: o.width > 100 && o.height > 100 };
    })()`;
    const want = JSON.stringify({ inside: true, centred: true, clear: true, shown: true });
    for (const end = Date.now() + 3000; Date.now() < end && JSON.stringify(await t.q(q)) !== want; ) await sleep(50);
    assert.deepEqual(await t.q(q), JSON.parse(want), what);
  };
  await fits("the column open");
  await t.send("Emulation.setDeviceMetricsOverride", { width: 760, height: 520, deviceScaleFactor: 1, mobile: false });
  await fits("after a resize, smaller");
  await t.click("#b-side");
  await t.until(`!$(".win").classList.contains("side-on")`, "the column closed", 5000);
  await fits("the column closed while it plays");
  await t.send("Emulation.setDeviceMetricsOverride", { width: 1300, height: 850, deviceScaleFactor: 1, mobile: false });
  await t.click("#b-side");
  await t.until(`$("#side").offsetWidth > 100`, "the column open again", 5000);
  await fits("the column opened again while it plays");
  assert.ok(!(await t.q(`$("#opening").hidden`)), "the opening still playing");
  await t.send("Emulation.clearDeviceMetricsOverride", {});
});

test("the contents' column is resized by its handle: a drag widens it and the pages' box narrows by as much; the width is kept after a reload; ← on the handle narrows it, a double-click puts its own width back (the user: a resizable column)", async () => {
  const sections = Array.from({ length: 3 }, (_, i) => `\\section{Part ${i + 1}}\nSome words of part ${i + 1}.`).join("\n");
  const { w, t } = await open({ "main.tex": doc(sections, "\\usepackage{hyperref}\n") });
  await t.send("Emulation.setDeviceMetricsOverride", { width: 1300, height: 850, deviceScaleFactor: 1, mobile: false });
  if (!(await t.q(`$(".win").classList.contains("side-on")`))) await t.click("#b-side");
  await t.until(`$("#side").offsetWidth > 100 && /Part 3/.test($("#side").textContent)`, "the contents beside the pages", 30000);
  // (the handle on the column's edge: placed, and shown, by an observer a frame after the column shows; grabbed before it, the
  // drag missed it; focused before it, hidden still, the focus stayed where it was and ← went to the pages)
  const onEdge = () => t.until(`!$(".grip").hidden && Math.abs($(".grip").getBoundingClientRect().left + $(".grip").offsetWidth / 2 - $("#side").getBoundingClientRect().right) < 2`, "the handle on the column's edge", 5000);
  await onEdge();
  const sizes = () => t.q(`[$("#side").offsetWidth, $("#stage").clientWidth]`);
  const [c0, s0] = await sizes();
  const g = await t.q(`(() => { const r = $(".grip").getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
  await t.drag(g[0], g[1], g[0] + 120, g[1]);
  await t.until(`$("#side").offsetWidth >= ${c0 + 110}`, "the column wider", 5000);
  const [c1, s1] = await sizes();
  assert.ok(Math.abs(c1 - c0 - 120) <= 2, `the column 120 px wider (${c0} to ${c1})`);
  assert.ok(Math.abs(s0 - s1 - (c1 - c0)) <= 2, `the pages' box narrower by as much (${s0} to ${s1})`);
  // (kept after a reload)
  await reloaded(t);
  await t.until(`+$("#pgn")?.textContent > 0 && $("#side")?.offsetWidth > 100`, "the pages and the column again", 60000);
  assert.ok(Math.abs((await t.q(`$("#side").offsetWidth`)) - c1) <= 2, "the width kept after a reload");
  // (the keyboard: ← narrows by 16 px; a double-click, the column's own width. The handle shown first: the column came back
  // empty, so the handle hidden, and was shown with the contents a frame before the observer shows the handle)
  await onEdge();
  await t.q(`$(".grip").focus()`);
  await t.key("ArrowLeft", "ArrowLeft", 37);
  const [c2, focus] = await t.q(`[$("#side").offsetWidth, ($("phitex-preview")?.shadowRoot?.activeElement ?? document.activeElement)?.className]`);
  assert.ok(Math.abs(c2 - (c1 - 16)) <= 2, `← on the handle: 16 px narrower: ${c2} px, from ${c1} (the focus on "${focus}")`);
  await t.mouse(...(await t.q(`(() => { const r = $(".grip").getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`)), 2);
  await t.until(`Math.abs($("#side").offsetWidth - ${c0}) <= 2`, "a double-click: the default width", 5000);
  if (process.env.PHITEX_SHOTS) await t.shot(join(process.env.PHITEX_SHOTS, "watch-column-resize.png"));
  assert.deepEqual(t.errors, []);
  await t.send("Emulation.clearDeviceMetricsOverride", {});
  await w.stop();
});

test("links work with a real mouse at a zoom under 100% (Fit at about 71%): a \\ref's window on hover, a \\cite's card, a click jumps and Back comes (the user: hover, cards and clicks did nothing at 71%)", async () => {
  const filler = (n) => Array.from({ length: n }, (_, i) => `Paragraph ${i} of filler words around nothing in particular, long enough to wrap.`).join("\n\n");
  const body = `\\section{Start}\nSee Section~\\ref{far} and \\cite{knuth} here.\n\n${filler(40)}\n\\section{Far}\\label{far}\nThe far section.\n\\begin{thebibliography}{9}\\bibitem{knuth} D. Knuth. The TeXbook. 1984.\\end{thebibliography}`;
  const { w, t } = await open({ "main.tex": doc(body, "\\usepackage{hyperref}\n") });
  await waitBuild(w, 1);
  // (a narrow pane, the contents beside the pages, zoomed to 75%: the page wider than the pane, as the user's at 71%)
  await t.send("Emulation.setDeviceMetricsOverride", { width: 760, height: 900, deviceScaleFactor: 1, mobile: false });
  await t.click("#b-zoom");
  await t.click(`[data-zoom="0.75"]`);
  await sleep(1500);
  const word = (s, off) => `(() => { for (const e of $$(".phx-text text")) { const s = e.textContent, i = s.indexOf(${JSON.stringify(s)}); if (i < 0) continue; const x = e.getExtentOfChar(i + ${off}), p = new DOMPoint(x.x + x.width / 2, x.y + x.height / 2).matrixTransform(e.getScreenCTM()); return [p.x, p.y]; } return null; })()`;
  const ref = await t.until(word("Section 2", 8), "the \\ref on the page", 30000);
  const zoom = await t.q(`$("#zs").textContent + " (" + Math.round($("#viewer .slot").getBoundingClientRect().width / 8.16) + "%)"`);
  const move = (x, y) => t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  // (hovered with the mouse's own moves: the target's window)
  await move(ref[0] - 40, ref[1] + 30);
  await move(ref[0], ref[1]);
  await t.until(`!!$(".peek:not([hidden])")`, `the \\ref's window on hover at ${zoom}`, 5000);
  await move(5, 600);
  await t.until(`!$(".peek:not([hidden])")`, "gone with the pointer", 5000);
  // (the \cite: its card)
  const cite = await t.until(word("[1]", 1), "the \\cite on the page", 10000);
  await move(cite[0], cite[1]);
  await t.until(`!!$(".peek.cite:not([hidden])") && /Knuth/.test($(".peek").textContent)`, `the \\cite's card on hover at ${zoom}`, 5000);
  await move(5, 600);
  await t.until(`!$(".peek:not([hidden])")`, "the card gone with the pointer", 5000);
  // (a click on the \ref: the view at the far section, and Back offered)
  const top0 = await t.q(`$("#stage").scrollTop`);
  await move(ref[0], ref[1]);
  await t.send("Input.dispatchMouseEvent", { type: "mousePressed", x: ref[0], y: ref[1], button: "left", buttons: 1, clickCount: 1 });
  await t.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: ref[0], y: ref[1], button: "left", buttons: 0, clickCount: 1 });
  await t.until(`$("#stage").scrollTop > ${top0} + 200`, `the click jumped at ${zoom}`, 5000);
  await t.until(`!!$(".pback") && !$(".pback").hidden`, "Back offered after the jump", 5000);
  assert.deepEqual(t.errors, []);
  await t.send("Emulation.clearDeviceMetricsOverride", {});
  await w.stop();
});

test("the column's handle dragged over a 120-page document holds the frame rate (no main-thread task over 50 ms, the pages laid out once, at its end); then the column closed, every page box at Page width is as wide as the others, scrolled through the whole document (the user: a 113-page deck crawled; page 13 narrower and indented over page 14)", async () => {
  const pages = Array.from({ length: 120 }, (_, i) => `${i % 10 === 0 ? `\\section{Part ${i / 10 + 1}}\n` : ""}Page ${i + 1} of the long document.\\newpage`).join("\n");
  const { w, t } = await open({ "main.tex": doc(pages, "\\usepackage{hyperref}\n") });
  await waitBuild(w, 1);
  await t.send("Emulation.setDeviceMetricsOverride", { width: 1400, height: 900, deviceScaleFactor: 1, mobile: false });
  // (at Page width, the user's)
  await t.click("#b-zoom");
  await t.click(`[data-zoom="fit"]`);
  if (!(await t.q(`$(".win").classList.contains("side-on")`))) await t.click("#b-side");
  await t.until(`$("#side").offsetWidth > 100 && /Part 12/.test($("#side").textContent) && +$("#pgn").textContent >= 120`, "the contents and the 120 pages", 60000);
  await t.until(`!$(".grip").hidden && Math.abs($(".grip").getBoundingClientRect().left + $(".grip").offsetWidth / 2 - $("#side").getBoundingClientRect().right) < 2`, "the handle on the column's edge", 5000);
  await sleep(500);
  const g = await t.q(`(() => { const r = $(".grip").getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
  const ev = await t.trace(async () => {
    await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: g[0], y: g[1] });
    await t.send("Input.dispatchMouseEvent", { type: "mousePressed", x: g[0], y: g[1], button: "left", buttons: 1, clickCount: 1 });
    for (let i = 1; i <= 90; i++) {
      await t.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: g[0] + 200 * Math.sin((i / 90) * Math.PI), y: g[1], button: "left", buttons: 1 });
      await sleep(16);
    }
    await t.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: g[0] + 60, y: g[1], button: "left", buttons: 0, clickCount: 1 });
    await sleep(300);
  });
  const run = ev.filter((e) => e.ph === "X" && (e.name === "RunTask" || e.name === "ThreadControllerImpl::RunTask"));
  const pid = ev.find((e) => e.name === "EventDispatch")?.pid;
  const long = run.filter((e) => e.pid === pid && e.dur > 50000).map((e) => +(e.dur / 1000).toFixed(1));
  assert.deepEqual(long, [], `no main-thread task over 50 ms through the drag: ${JSON.stringify(long)}`);
  // (the column closed: every page box at Page width the same width, the whole document scrolled through)
  await t.click("#b-side");
  await t.until(`!$(".win").classList.contains("side-on")`, "the column closed", 5000);
  const widths = new Set();
  for (let k = 0; k < 120; k += 7) {
    await t.q(`$("#stage").scrollTop = $$("#viewer .slot")[${k}].offsetTop`);
    await sleep(120);
    for (const x of await t.q(`$$("#viewer .slot").map((s) => Math.round(s.getBoundingClientRect().width))`)) widths.add(x);
  }
  await sleep(500);
  for (const x of await t.q(`$$("#viewer .slot").map((s) => Math.round(s.getBoundingClientRect().width))`)) widths.add(x);
  assert.equal(widths.size, 1, `every page box one width at Page width: ${[...widths].join(", ")}`);
  // (Page width: the stage's width less its margins, as it is now, the column closed)
  const sw = await t.q(`$("#stage").clientWidth`), pw = [...widths][0];
  assert.ok(pw <= sw && pw >= sw - 60, `the page as wide as the stage gives (${pw} in ${sw})`);
  assert.deepEqual(t.errors, []);
  await t.send("Emulation.clearDeviceMetricsOverride", {});
  await w.stop();
});

/**
 * The contents' entries and a jump: the column open at 1300 x 850, its titles once `last` is
 * among them; entry `title` clicked, the page it names in view and the heading's line (the text
 * layer's, `heading` a pattern of it) near the view's top.
 */
async function contentsJump(t, last, title, heading) {
  await t.send("Emulation.setDeviceMetricsOverride", { width: 1300, height: 850, deviceScaleFactor: 1, mobile: false });
  if (!(await t.q(`$(".win").classList.contains("side-on")`))) await t.click("#b-side");
  await t.until(`$("#side").offsetWidth > 100 && $$(".phx-outline .phx-t").some((a) => a.textContent === ${JSON.stringify(last)})`, "the contents beside the pages", 60000);
  assert.equal(await t.q(`$(".win").classList.contains("side-empty")`), false, "the column shown, not empty");
  const titles = await t.q(`$$(".phx-outline .phx-t").map((a) => a.textContent)`);
  const row = await t.q(`(() => { const a = $$(".phx-outline .phx-t").find((a) => a.textContent === ${JSON.stringify(title)}); a.scrollIntoView({ block: "center" }); return +a.closest(".phx-row").querySelector(".phx-p").textContent; })()`);
  // (the pages' layout at rest first: the column coming in or the resize fits the pages to the
  // narrower stage a moment later, and a jump made before it is scrolled by as much after)
  let was = null;
  for (let same = 0, end = Date.now() + 20000; same < 2; await sleep(200)) {
    assert.ok(Date.now() < end, "the pages' layout at rest");
    const now = await t.q(`(() => { const b = $$("#viewer .slot").at(-1)?.getBoundingClientRect(); return b ? [b.width, b.height, $("#stage").scrollHeight].map(Math.round).join() : null; })()`);
    same = now && now === was ? same + 1 : 0;
    was = now;
  }
  await t.click(`.phx-outline li[data-i="${titles.indexOf(title)}"] > .phx-row .phx-t`);
  await t.until(`+$("#pgin").value === ${row}`, `page ${row} in view, the entry's`, 10000);
  // (the heading's line on that page, near the view's top: the entry's place, not the page's top)
  const at = await t.until(
    `(() => { const s = $$("#viewer .slot")[${row - 1}]; const l = s?.querySelector(".phx-text"); if (!l || l.matches("[data-pending], [data-hold]")) return null; const x = [...l.querySelectorAll("text")].find((x) => ${heading}.test(x.textContent)); if (!x) return null; const b = x.getBoundingClientRect(), v = $("#stage").getBoundingClientRect(); return { top: b.top - v.top, page: s.getBoundingClientRect().top - v.top }; })()`,
    "the heading's line on the page",
    10000,
  );
  return { titles, row, at };
}

/** The `.phx-row` page number of the contents' entry titled `title`. */
const entryPage = (title) => `+$$(".phx-outline li").find((li) => li.querySelector(":scope > .phx-row .phx-t").textContent === ${JSON.stringify(title)})?.querySelector(".phx-p")?.textContent`;

test("the contents without hyperref: every section and subsection from the document's own table of contents entries, nested, each a click away from its heading's page and place; with \\tableofcontents the entries land on the headings, not on the contents page (the user: a 120-section paper without hyperref had no Contents)", async () => {
  // (each section's text its own: the pages' glyphs are placed in the sources by their text)
  const sections = Array.from({ length: 40 }, (_, i) => `\\section{Topic ${i + 1}}\n${prose(12, i + 1)}${i === 6 ? "\n\\subsection{A detail}\nMore words." : ""}`).join("\n\n");
  const bib = "\\begin{thebibliography}{1}\\bibitem{k} D. Knuth. 1984.\\end{thebibliography}";
  const { w, t } = await open({ "main.tex": doc(`${sections}\n${bib}`) });
  await waitBuild(w, 1);
  const { titles, row, at } = await contentsJump(t, "40 Topic 40", "20 Topic 20", /^\s*20\s*Topic 20\s*$/);
  assert.equal(titles.length, 41, `every section and the subsection: ${titles.join(" | ")}`);
  assert.ok(row > 3, `the 20th section well into the document (page ${row})`);
  assert.ok(at.top >= 0 && at.top < 120, `the heading near the view's top (${Math.round(at.top)} px)`);
  assert.ok(at.top - at.page > 30, "the place on the page, not its top");
  // (the subsection nested under its section)
  assert.equal(await t.q(`$$(".phx-outline li").find((li) => li.querySelector(":scope > .phx-row .phx-t").textContent === "7 Topic 7").querySelector(":scope > ul .phx-t")?.textContent`), "7.1 A detail");
  // (a \tableofcontents first: its lines show the titles too, from the .toc; the entries still go to the headings)
  w.write("main.tex", doc(`\\tableofcontents\n\\newpage\n${sections}\n${bib}`));
  await waitBuild(w, 2, 120000);
  await t.until(`${entryPage("2 Topic 2")} > 1`, "the entries again, past the contents page", 60000);
  const again = await contentsJump(t, "40 Topic 40", "2 Topic 2", /^\s*2\s*Topic 2\s*$/);
  assert.ok(again.row >= 2, `section 2 on its page after the contents (page ${again.row})`);
  assert.ok(again.at.top >= 0 && again.at.top < 120, `its heading near the view's top (${Math.round(again.at.top)} px)`);
  assert.deepEqual(t.errors, []);
  await t.send("Emulation.clearDeviceMetricsOverride", {});
  await w.stop();
});

test("the contents with hyperref are its bookmarks, as before: their titles (unnumbered, as hyperref makes them), pages and places", async () => {
  const sections = Array.from({ length: 12 }, (_, i) => `\\section{Topic ${i + 1}}\n${prose(12, i + 1).replace(/~?\\cite\{k\}/g, "")}`).join("\n\n");
  const { w, t } = await open({ "main.tex": doc(sections, "\\usepackage{hyperref}\n") });
  await waitBuild(w, 1);
  const { titles, row, at } = await contentsJump(t, "Topic 12", "Topic 10", /^\s*10\s*Topic 10\s*$/);
  // (hyperref's titles, unnumbered: its bookmarks, not the .toc's entries)
  assert.deepEqual(titles, Array.from({ length: 12 }, (_, i) => `Topic ${i + 1}`));
  assert.ok(row > 1, `the 10th section past the first page (page ${row})`);
  assert.ok(at.top >= 0 && at.top < 120, `the heading near the view's top (${Math.round(at.top)} px)`);
  assert.deepEqual(t.errors, []);
  await t.send("Emulation.clearDeviceMetricsOverride", {});
  await w.stop();
});

test("the contents' open or closed is the user's: a narrow panel (a drawer) starts with them closed and never opens them by itself; opened there, kept open when it widens; closed, kept closed after a resize and a reload (the user: Contents opened itself again when the window narrowed)", async () => {
  const sections = Array.from({ length: 3 }, (_, i) => `\\section{Part ${i + 1}}\nSome words of part ${i + 1}.`).join("\n");
  const size = (width) => t.send("Emulation.setDeviceMetricsOverride", { width, height: 800, deviceScaleFactor: 1, mobile: false });
  const dir = project({ "main.tex": doc(sections, "\\usepackage{hyperref}\n") });
  const w = new Watch(dir, { home });
  const t = await browser.tab("about:blank");
  await size(480);
  await t.go(await w.url());
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page", 240000);
  const on = () => t.q(`$(".win").classList.contains("side-on")`);
  await sleep(1500);
  assert.equal(await on(), false, "a narrow panel: the contents closed at first");
  await t.click("#b-side");
  await t.until(`$(".win").classList.contains("side-on")`, "opened by the user", 5000);
  await size(1200);
  await sleep(500);
  assert.equal(await on(), true, "opened, kept open as the panel widens");
  await t.click("#b-side");
  await t.until(`!$(".win").classList.contains("side-on")`, "closed by the user", 5000);
  await size(480);
  await sleep(300);
  await size(1200);
  await sleep(500);
  assert.equal(await on(), false, "closed, kept closed through a narrow and a wide panel");
  await reloaded(t);
  await t.until(`+$("#pgn")?.textContent > 0`, "the pages again", 60000);
  await sleep(800);
  assert.equal(await on(), false, "closed, kept closed after a reload");
  await t.send("Emulation.clearDeviceMetricsOverride", {});
  await w.stop();
});

test("the tips never move the pages: the tour floats over them as a popover does, the stage where it is without it; one tour a visit, none on the next (the user: the tour pushed the pages 280 px down until Got it)", async () => {
  const fresh = mkdtempSync(join(process.env.PHITEX_BROWSER_TMP ?? tmpdir(), "phitex-home-"));
  const dir = project({ "main.tex": doc("\\section{One}\nA first page with some words on it.") });
  const w = new Watch(dir, { home: fresh });
  const t = await browser.tab(await w.url());
  const top = `Math.round($("#stage").getBoundingClientRect().top - $(".bar").getBoundingClientRect().bottom)`;
  const before = await t.until(`$("#stage") && $(".bar") ? String(${top}) : null`, "the panel", 30000).then(Number);
  await t.until(`+$("#pgn")?.textContent > 0`, "the first page", 240000);
  await t.until(`!$("#tip").hidden`, "the tour, by itself after the first page", 15000);
  assert.equal(await t.q(top), before, "the stage where it was, the tour up");
  assert.equal(await t.q(`getComputedStyle($(".stagebox")).paddingTop`), "0px", "no room made above the pages");
  await t.q(`$("#tip [data-t=skip]").click()`);
  await t.until(`$("#tip").hidden`, "the tour skipped", 5000);
  assert.equal(await t.q(top), before, "the stage where it was, the tour gone");
  // (the next visit: no tour by itself)
  await reloaded(t);
  await t.until(`+$("#pgn")?.textContent > 0`, "the pages again", 60000);
  await sleep(3000);
  assert.equal(await t.q(`$("#tip").hidden`), true, "no tour on the next visit");
  await w.stop();
});

test("the opening plays whenever no page is ready: a first open shows it before the first page, never a blank pane (the user: a second project's first open was blank for 2-3 s)", async () => {
  const dir = project({ "main.tex": doc(`\\section{One}\n${"Words to typeset on a page. ".repeat(200)}`) });
  const w = new Watch(dir, { home });
  const t = await browser.tab(await w.url());
  let seen = false;
  for (const end = Date.now() + 240000; Date.now() < end; await sleep(30)) {
    const s = await t.q(`[!!$("#opening") && !$("#opening").hidden, +($("#pgn")?.textContent ?? 0)]`).catch(() => [false, 0]);
    if (s[0]) seen = true;
    if (s[1] > 0) break;
  }
  assert.ok(seen, "the opening up before the first page");
  await w.stop();
});

test("the status says the last build's own time; a build that changed nothing says Up to date, no time; Rebuild says Rebuilt and its time (the user: First page · 38 s after a 231 ms edit; built in 0 ms; Rebuild did nothing to see)", async () => {
  const body = "\\section{One}\nA first page.\n% a comment\n";
  const { w, t } = await open({ "main.tex": doc(body) });
  await waitBuild(w, 1);
  const st = () => t.q(`[$("#sttext").textContent, $("#stmore").textContent]`);
  w.write("main.tex", doc(body.replace("A first page.", "A first page, edited.")));
  await waitBuild(w, 2);
  await sleep(800);
  const [a, am] = await st();
  assert.ok(!/^First/.test(a), `an edit's own status, not the first build's: ${a} ${am}`);
  assert.match(am, /\d+(\.\d+)? m?s/, "with its time");
  // (one keystroke, one time: the build's, said once; its paint after it changed it again ("Built · 54 ms", then "· 82 ms"))
  await t.q(`(() => { window.__times = []; new MutationObserver(() => window.__times.push($("#stmore").textContent)).observe($("#stmore"), { childList: true, characterData: true, subtree: true }); return 1; })()`);
  w.write("main.tex", doc(body.replace("A first page.", "A first page, edited again.")));
  await waitBuild(w, 3);
  await sleep(1200);
  const said = [...new Set(await t.q(`window.__times.filter((x) => /\\d/.test(x))`))];
  // (said at most once: none when its time reads as the last one's did)
  assert.ok(said.length <= 1, `one edit, one time said: ${JSON.stringify(said)}`);
  w.write("main.tex", doc(body.replace("A first page.", "A first page, edited again.").replace("% a comment", "% a comment, changed")));
  await waitBuild(w, 4);
  await sleep(800);
  const [b, bm] = await st();
  assert.equal(b, "Up to date", "a build that changed no page");
  assert.equal(bm, "", "no time for it");
  await t.click("#go");
  await waitBuild(w, 5);
  await t.until(`$("#sttext").textContent === "Rebuilt"`, "Rebuild says it rebuilt", 10000);
  assert.match(await t.q(`$("#stmore").textContent`), /\d/, "with its time");
  await w.stop();
});

/** The names Download PDF saves as: each anchor clicked, its `download` recorded instead of followed. */
async function downloadName(t) {
  await t.js(`(() => { window.__dl = []; HTMLAnchorElement.prototype.click = function () { window.__dl.push(this.download); }; return 1; })()`);
  await t.click("#pdf");
  await t.until(`window.__dl.length > 0`, "the download", 30000);
  return t.js(`window.__dl[0]`);
}

test("Download PDF names the file after the PDF's title (hyperref's pdftitle, Unicode kept, characters a file name can't hold dropped), and after the main file without one (the user: every download was doc.pdf, numbered)", async () => {
  const { w, t } = await open({ "main.tex": doc("Hello.", "\\usepackage{hyperref}\n\\hypersetup{pdftitle={Über die Zeta: A/B Study}}\n") });
  await waitBuild(w, 1);
  assert.equal(await downloadName(t), "Über die Zeta A B Study.pdf");
  // (the watch's own header, however the browser saves it)
  assert.equal(await t.js(`fetch("doc.pdf").then((r) => r.headers.get("content-disposition"))`), `attachment; filename="_ber die Zeta A B Study.pdf"; filename*=UTF-8''%C3%9Cber%20die%20Zeta%20A%20B%20Study.pdf`);
  await w.stop();

  const dir = project({ "thesis.tex": doc("No title here.") });
  const w2 = new Watch(dir, { home, file: "thesis.tex" });
  const t2 = await browser.tab(await w2.url());
  await t2.until(`+$("#pgn")?.textContent > 0`, "the first page", 240000);
  await waitBuild(w2, 1);
  assert.equal(await downloadName(t2), "thesis.pdf");
  await w2.stop();
});
