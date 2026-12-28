// The session's copy of a file against the editor's: a change carrying the
// editor's length after it, a copy that drifted (edits applied twice, as an
// Overleaf history restore's were) asks the host for the whole text again,
// once until it comes, and the text that comes is diffed in.
import { test } from "node:test";
import assert from "node:assert/strict";
import { PreviewSession, type EditorHost } from "../src/session.ts";
import { Batch, textSum, type Edit } from "../src/edits.ts";
import { plainWhy } from "../src/words.ts";

test("a change whose length is not the session's asks the editor for its text again", () => {
  let open!: (f: string, t: string) => void;
  let change!: (f: string, es: Edit[], len?: number) => void;
  const asked: string[] = [];
  const host: EditorHost = {
    loadProject: async () => ({}),
    onOpen: (cb) => (open = cb),
    onChanges: (cb) => (change = cb),
    resend: (f) => asked.push(f),
  };
  const core = { request: async () => ({ ok: true, json: {} }) };
  const sink = new Proxy({}, { get: () => () => undefined });
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined });
  open("main.tex", "hello world");
  // (agreeing: nothing asked)
  change("main.tex", [{ from: 5, to: 5, text: "," }], 12);
  assert.equal(s.text("main.tex"), "hello, world");
  assert.deepEqual(asked, []);
  // (the editor says 18 after " there": the session has 18 too; then a
  // change the session got twice: its copy 4 longer than the editor's)
  change("main.tex", [{ from: 12, to: 12, text: " there" }], 18);
  change("main.tex", [{ from: 0, to: 0, text: "Oh, " }], 22);
  change("main.tex", [{ from: 0, to: 0, text: "Oh, " }], 22);
  assert.deepEqual(asked, ["main.tex"]);
  // (once until the text comes)
  change("main.tex", [{ from: 0, to: 0, text: "!" }], 23);
  assert.deepEqual(asked, ["main.tex"]);
  // (the whole text again: diffed in, the copy the editor's)
  open("main.tex", "!Oh, hello, world there");
  assert.equal(s.text("main.tex"), "!Oh, hello, world there");
  change("main.tex", [{ from: 23, to: 23, text: "." }], 24);
  assert.deepEqual(asked, ["main.tex"]);
});

// A change that kept the length but not the text (a same-length paste
// misapplied): the length agrees, the sum given as typing pauses does not,
// and the editor's text is asked for again.
test("a same-length difference is found by the editor's sum", () => {
  let open!: (f: string, t: string) => void;
  let change!: (f: string, es: Edit[], len?: number, sum?: number) => void;
  const asked: string[] = [];
  const host: EditorHost = { loadProject: async () => ({}), onOpen: (cb) => (open = cb), onChanges: (cb) => (change = cb), resend: (f) => asked.push(f) };
  const core = { request: async () => ({ ok: true, json: {} }) };
  const sink = new Proxy({}, { get: () => () => undefined });
  new PreviewSession(host, core as never, sink as never, { schedule: () => undefined });
  open("t.tex", "alpha & 1.25");
  // (the session given a change the editor never made, the same length)
  change("t.tex", [{ from: 0, to: 5, text: "ALPHA" }], 12);
  assert.deepEqual(asked, []);
  // (the editor's pause: its length and sum, its text still "alpha & 1.25")
  change("t.tex", [], 12, textSum("alpha & 1.25"));
  assert.deepEqual(asked, ["t.tex"]);
});

// Collaborators' cursors (Overleaf's): each the word at its place marked on
// the page whose glyphs are here, in its hue with its label, never through
// the user's own (scrolling) mark; a page whose glyphs come later shows it
// then; [] clears.
test("collaborators' cursors mark their words on the pages, apart from the user's", () => {
  let open!: (f: string, t: string) => void;
  const host: EditorHost = { loadProject: async () => ({}), onOpen: (cb) => (open = cb), onChanges: () => undefined };
  const core = { request: async () => ({ ok: false }) };
  const shown: unknown[][] = [];
  const marked: number[] = [];
  const sink = new Proxy(
    { others: (m: unknown[]) => shown.push(m), mark: (k: number) => marked.push(k) },
    { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) },
  );
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined });
  open("main.tex", "hello world\nsecond line\n");
  const w = s as unknown as { opened: boolean; hashes: string[]; glyphCache: Map<string, unknown[]>; drawPeers(): void };
  w.opened = true;
  w.hashes = ["a", "b"];
  // (page 1 has "world" at bytes 6..11, a glyph a byte, 6 pt apart)
  const g = (i: number) => ({ x: 72 + 6 * i, y: 100, file: "main.tex", start: i, end: i + 1, synth: false });
  w.glyphCache.set("1:b", [6, 7, 8, 9, 10].map(g));
  s.others("main.tex", [
    { label: "Ann", hue: 200, pos: 8 },
    { label: "Bo", hue: 20, pos: 15 },
  ]);
  const last = () => shown[shown.length - 1] as { k: number; boxes: number[][]; label: string; hue: number }[];
  // (Ann in "world" on page 1; Bo's line not on a page here: not shown)
  assert.deepEqual(last().map((m) => [m.k, m.label, m.hue]), [[1, "Ann", 200]]);
  assert.ok(last()[0].boxes.length > 0);
  // (Bo's page's glyphs come: Bo shown too)
  w.glyphCache.set("0:a", [12, 13, 14, 15, 16, 17].map(g));
  w.drawPeers();
  assert.deepEqual(last().map((m) => [m.k, m.label]), [[1, "Ann"], [0, "Bo"]]);
  // (never the user's own mark, which scrolls)
  assert.deepEqual(marked, []);
  // (a build makes page 1 again: its new hash's glyphs not here yet, Ann
  // keeps her mark, no blink; they come and she is drawn from them)
  const before = last()[0];
  w.hashes = ["a", "c"];
  w.drawPeers();
  assert.deepEqual(last().map((m) => [m.k, m.label]), [[1, "Ann"], [0, "Bo"]]);
  assert.deepEqual(last()[0], before);
  w.glyphCache.set("1:c", [6, 7, 8, 9, 10].map((i) => ({ ...g(i), x: 80 + 6 * i })));
  w.drawPeers();
  assert.notDeepEqual(last()[0].boxes, before.boxes);
  // (her page here and her word not on it: dropped)
  w.glyphCache.set("1:c", [18, 19].map(g));
  w.drawPeers();
  assert.deepEqual(last().map((m) => m.label), ["Bo"]);
  s.others("main.tex", []);
  assert.deepEqual(last(), []);
});

// A problem's culprit on the pages (the wavy underline): its bytes' glyphs,
// on every page that typesets them.
test("a range's boxes on the pages", async () => {
  let open!: (f: string, t: string) => void;
  const host: EditorHost = { loadProject: async () => ({}), onOpen: (cb) => (open = cb), onChanges: () => undefined };
  const core = { request: async () => ({ ok: false }) };
  const sink = new Proxy({}, { get: () => () => undefined });
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined });
  open("main.tex", "hello \\oops world\n");
  const w = s as unknown as { opened: boolean; hashes: string[]; glyphCache: Map<string, unknown[]> };
  w.opened = true;
  w.hashes = ["a"];
  const g = (i: number) => ({ x: 72 + 6 * i, y: 100, file: "main.tex", start: i, end: i + 1, synth: false });
  w.glyphCache.set("0:a", [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 12, 13].map(g));
  const got = await s.boxesOf("main.tex", 6, 11);
  assert.equal(got.length, 1);
  assert.equal(got[0].k, 0);
  assert.ok(got[0].boxes.length > 0);
  assert.deepEqual(await s.boxesOf("other.tex", 0, 3), []);
  // (as TeX names it, "./main.tex"; a culprit not typeset, an undefined
  // command's name at 14..20: the typeset word nearest it, bytes 12..13)
  const near = await s.boxesOf("./main.tex", 14, 20);
  assert.equal(near.length, 1);
  assert.deepEqual(near[0].boxes, (await s.boxesOf("main.tex", 12, 14))[0].boxes);
});

// A problem's place while a page's origins are not made yet (a build's
// pages streaming, a diff's before its build is in): not known (null), not
// "nowhere"; found on a page that is made, it is known. Taken for none, the
// problems' marks went from the scrollbar while a diff was typeset, and
// Stop comparing then left none (the browser suite's scrollbar test).
test("a range's place is not known while a page's origins are not made", async () => {
  let open!: (f: string, t: string) => void;
  const host: EditorHost = { loadProject: async () => ({}), onOpen: (cb) => (open = cb), onChanges: () => undefined };
  let made = false;
  const none = { files: ["main.tex"], files_from: 0, n: 0, file: "", start: "", end: "", synth: "", x: "", y: "" };
  const core = { request: async (r: { op: string }) => (r.op === "origins" && made ? { ok: true, json: none } : { ok: false, error: "page 1's origins are not made yet" }) };
  const sink = new Proxy({}, { get: () => () => undefined });
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined });
  open("main.tex", "hello world, and more words after it\n");
  const w = s as unknown as { opened: boolean; hashes: string[]; glyphCache: Map<string, unknown[]> };
  w.opened = true;
  w.hashes = ["a", "b"];
  const g = (i: number) => ({ x: 72 + 6 * i, y: 100, file: "main.tex", start: i, end: i + 1, synth: false });
  w.glyphCache.set("0:a", [0, 1, 2, 3, 4].map(g));
  // (on page 0, made: found, page 1 not made or not)
  assert.equal((await s.placesOf("main.tex", 1, 3))?.[0].k, 0);
  // (far from any glyph of page 0, page 1 still to come: not known; boxesOf, none found)
  assert.equal(await s.placesOf("main.tex", 300, 304), null);
  assert.deepEqual(await s.boxesOf("main.tex", 300, 304), []);
  // (page 1 made, with none of it nor near it: nowhere)
  made = true;
  assert.deepEqual(await s.placesOf("main.tex", 300, 304), []);
});

// A core that fetches its own packs (Shelf, through the host): the host's
// pack events are the panel's package state, loading then done with their
// bytes, or failed (it said "0 package files" all through the downloads).
test("the host's pack events are the packages fetched", () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  let emit!: (e: unknown) => void;
  const core = { request: async () => ({ ok: false }), onEvent: (cb: (e: unknown) => void) => (emit = cb) };
  const told: { loading: string[]; done?: string[]; failed?: { name: string }[]; bytes?: number }[] = [];
  const sink = new Proxy({ packages: (p: (typeof told)[number]) => told.push(p) }, { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) });
  new PreviewSession(host, core as never, sink as never, { schedule: () => undefined });
  emit({ event: "pack", id: "latex-1", state: "fetching" });
  emit({ event: "pack", id: "amsmath-1", state: "fetching" });
  assert.deepEqual(told.at(-1)!.loading, ["latex-1", "amsmath-1"]);
  emit({ event: "pack", id: "latex-1", state: "done", bytes: 3000 });
  emit({ event: "pack", id: "amsmath-1", state: "failed" });
  emit({ event: "pack", id: "latex-1", state: "done", bytes: 3000 });
  const last = told.at(-1)!;
  assert.deepEqual(last.loading, []);
  assert.deepEqual(last.done, ["latex-1"]);
  assert.equal(last.bytes, 3000);
  assert.deepEqual(last.failed?.map((f) => f.name), ["amsmath-1"]);
});

// The engine's own records of a pack (`progress`, `phase: "fetching"`: what the editor's
// status bar says, "Fetching amsmath.sty (3 of 4)") are the packages' state in every session,
// a watch's (remote) or a core's: a core's had read them as typesetting's progress, and its
// host had dropped them, so the sheet said "Starting the engine" under the status bar's
// "Fetching". They say a pack is being read (loading); only a download is fetched: the host's
// pack events (a wasm core's) or the record's `downloaded` (phitex's own Shelf). A pack kept
// on this machine is told by records alone and is no download (a reload's latex and l3kernel
// counted as fetched, ci-reload's budget of none). A pack told by both counts once, shown by its file.
for (const remote of [false, true]) {
  test(`a pack's records say it is read; only downloads are fetched, once with the host's (${remote ? "a watch" : "a core"})`, () => {
    const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
    let emit!: (e: unknown) => void;
    const core = { request: async () => ({ ok: false }), onEvent: (cb: (e: unknown) => void) => (emit = cb) };
    const told: { loading: string[]; done?: string[]; bytes?: number }[] = [];
    const streamed: string[] = [];
    const sink = new Proxy(
      { packages: (p: (typeof told)[number]) => told.push(p), streaming: (s: { phase: string } | null) => s && streamed.push(s.phase) },
      { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) },
    );
    new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, ...(remote ? { remote: { source: () => undefined } } : {}) });
    const rec = (name: string, pack: string, done: number, total: number) => emit({ event: "progress", phase: "fetching", pass: 1, pages: 0, name, pack, done, total });
    // (kept on this machine: the records alone)
    rec("latex.ltx", "latex-1", 0, 1);
    assert.deepEqual(told.at(-1)!.loading, ["latex.ltx"]);
    rec("latex.ltx", "latex-1", 1, 1);
    assert.deepEqual(told.at(-1)!.loading, []);
    assert.deepEqual(told.at(-1)!.done, []);
    // (downloaded: the record and the host's pack events, the same pack)
    rec("amsmath.sty", "amsmath-1", 1, 2);
    emit({ event: "pack", id: "amsmath-1", state: "fetching" });
    assert.deepEqual(told.at(-1)!.loading, ["amsmath.sty"]);
    emit({ event: "pack", id: "amsmath-1", state: "done", bytes: 5000 });
    rec("amsmath.sty", "amsmath-1", 2, 2);
    const last = told.at(-1)!;
    assert.deepEqual(last.loading, []);
    assert.deepEqual(last.done, ["amsmath.sty"]);
    assert.equal(last.bytes, 5000);
    // (downloaded by phitex's own Shelf: its record says so, no host's events)
    rec("tikz.sty", "pgf-1", 2, 3);
    assert.deepEqual(told.at(-1)!.loading, ["tikz.sty"]);
    emit({ event: "progress", phase: "fetching", pass: 1, pages: 0, name: "tikz.sty", pack: "pgf-1", done: 3, total: 3, downloaded: true });
    assert.deepEqual(told.at(-1)!.loading, []);
    assert.deepEqual(told.at(-1)!.done, ["amsmath.sty", "tikz.sty"]);
    // (never a page's progress)
    assert.deepEqual(streamed, []);
    // (asked, its arrival never told, typesetting begun (a watch's step): read, not fetched)
    if (remote) {
      rec("calc.sty", "tools-1", 3, 4);
      emit({ event: "progress", phase: "typesetting", pass: 1, pages: 0 });
      assert.deepEqual(told.at(-1)!.loading, []);
      assert.deepEqual(told.at(-1)!.done, ["amsmath.sty", "tikz.sty"]);
    }
  });
}

// A tab that joins `phitex watch` while its build fetches (a first build's format pack,
// seconds on a slow line) is told the build's last record with `status`: it had said
// "Starting phitex watch" until the next record, the status bar "Fetching …" meanwhile.
test("a tab that joins mid-fetch is given the build's step", async () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  const fetching = { event: "progress", phase: "fetching", pass: 1, pages: 0, name: "pdflatex.fmt", pack: "pdflatex-1", done: 0, total: 1 };
  const core = {
    request: async (r: { op: string }) => (r.op === "status" ? { ok: true, json: { pages: 0, building: true, progress: fetching } } : r.op === "pages" ? { ok: true, json: { pages: [], inexact: [] } } : { ok: false }),
    onEvent: () => undefined,
  };
  const told: { loading: string[] }[] = [];
  const sink = new Proxy({ packages: (p: (typeof told)[number]) => told.push(p) }, { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) });
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, remote: { source: () => undefined } });
  await s.start();
  assert.deepEqual(told.at(-1)?.loading, ["pdflatex.fmt"]);
});

// A core that queues an edit (phitex-live's view: the build comes later,
// with `settled`): the keystroke is timed then, with that build's own time
// and parts, never the last build's (a reopen's 7.8 s said as a letter's).
test("a queued keystroke is timed by its own build", () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  const said: string[] = [];
  const sink = new Proxy({ latency: (s: string, d?: string) => said.push(`${s}\n${d}`) }, { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) });
  const s = new PreviewSession(host, { request: async () => ({ ok: false }) } as never, sink as never, { schedule: () => undefined });
  const w = s as unknown as { queued: { t0: number; tSend: number; tBack: number } | null; queuedLatency(e: unknown): void; now(): number };
  // (no keystroke queued: a reopen's settled says nothing)
  w.queuedLatency({ event: "settled", ms: 7847, ran: 0, kept: 0 });
  assert.deepEqual(said, []);
  const t = w.now();
  w.queued = { t0: t - 5, tSend: t - 4, tBack: t - 3 };
  w.queuedLatency({ event: "settled", ms: 2.5, ran: 3, kept: 97, passes: 1 });
  assert.equal(said.length, 1);
  assert.match(said[0], /build 2\.5 ms/);
  assert.match(said[0], /rebuilt +3 of 100 steps, 1 pass/);
  assert.equal(w.queued, null);
});

// The watch answers a request and sends its events on one socket, but a
// reply made before the pages' origins came can go out after the
// `origins` event that says they came (view.rs answers, then waits for
// the socket the broadcast holds). A lookup begun after that event must
// ask again, not share the request already in flight, whose answer is
// "not made yet": the problems' underlines, looked up again on the event,
// drew nothing until the next build (the browser suite's "kinds filter"
// red, 1 run in N, the overfull box's bar never on the page).
test("a page's glyphs asked before its origins came are asked again after the origins event", async () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  let emit!: (e: unknown) => void;
  const held: ((r: unknown) => void)[] = [];
  const core = {
    request: (r: { op: string }) => (r.op === "origins" ? new Promise((go) => held.push(go)) : Promise.resolve({ ok: false })),
    onEvent: (cb: (e: unknown) => void) => (emit = cb),
  };
  const sink = new Proxy({}, { get: () => () => undefined });
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, remote: { source: () => undefined } });
  const w = s as unknown as { opened: boolean; hashes: string[] };
  w.opened = true;
  w.hashes = ["a"];
  const b64 = (xs: number[], f = false) => {
    const d = new DataView(new ArrayBuffer(4 * xs.length));
    xs.forEach((x, i) => (f ? d.setFloat32(4 * i, x, true) : d.setUint32(4 * i, x, true)));
    return btoa(String.fromCharCode(...new Uint8Array(d.buffer)));
  };
  const page = { files: ["main.tex"], files_from: 0, n: 3, file: b64([0, 0, 0]), start: b64([6, 7, 8]), end: b64([7, 8, 9]), synth: b64([0]), x: b64([72, 78, 84], true), y: b64([100, 100, 100], true) };
  // (the status's lookup: its request sent, the origins not made yet)
  const first = s.boxesOf("main.tex", 6, 9);
  await new Promise((go) => setTimeout(go, 0));
  assert.equal(held.length, 1);
  // (the origins event overtakes that request's answer; the panel looks up again)
  emit({ event: "origins", pages: [1], edits: [] });
  const again = s.boxesOf("main.tex", 6, 9);
  await new Promise((go) => setTimeout(go, 0));
  held[0]({ ok: false, error: "page 0's origins are not made yet" });
  assert.equal(held.length, 2, "asked again after the event");
  held[1]({ ok: true, json: page });
  // (the first lookup's answer was of before: it too asks again, the same request)
  assert.equal((await first).length, 1);
  assert.equal(held.length, 2);
  const got = await again;
  assert.equal(got.length, 1, "the boxes found on the page");
  assert.equal(got[0].k, 0);
  // (and the stale answer kept nothing: the page's glyphs are the new ones)
  assert.equal((await s.boxesOf("main.tex", 6, 9)).length, 1);
});

// A core that ran out of the memory it got (the Overleaf extension's
// host names the size and what to close): said, not reopened; the same
// document would outgrow it again, and the reopen's second trap said
// "again: the preview stops here" over the host's words.
test("a core that outgrew its memory is said, not reopened", async () => {
  const host: EditorHost = { loadProject: async () => ({ "main.tex": "x" }), onOpen: () => undefined, onChanges: () => undefined };
  const ops: string[] = [];
  const why = "core trapped (thread 2): This document needs more than the 2 GiB of memory PhiTeX's engine got in this tab: close them.";
  const core = { request: async (r: { op: string }) => (ops.push(r.op), r.op === "status" ? { ok: false, error: why } : { ok: false }) };
  const said: string[] = [];
  const sink = new Proxy({ error: (e: string) => said.push(e) }, { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) });
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined });
  const w = s as unknown as { opened: boolean; core: { request(r: unknown): Promise<unknown> }; chain: Promise<unknown> };
  w.opened = true;
  await w.core.request({ op: "status" });
  await w.chain;
  assert.deepEqual(ops, ["status"], "no reopen");
  // (said in plain words: the hosts' "core trapped (…):" tag dropped)
  assert.deepEqual(said, ["This document needs more than the 2 GiB of memory PhiTeX's engine got in this tab: close them."]);
  assert.equal(w.opened, false);
});

test("a core's error in plain words: its tag dropped, a raw error a crash", () => {
  assert.equal(plainWhy("core trapped (thread 0): RuntimeError: unreachable"), "The engine crashed (RuntimeError: unreachable).");
  assert.equal(plainWhy("core trapped (lost): This document needs more than the 4 GiB of memory PhiTeX can use in a browser."), "This document needs more than the 4 GiB of memory PhiTeX can use in a browser.");
  assert.equal(plainWhy("phitex watch exited"), "phitex watch exited.");
});

// `phitex watch`'s Compare (the watch's diff): the diff shown before it is
// typeset (its `settled`: the pages answered are the diff's, none yet), then
// each of its pages as its build ships it (`page`), then its build in
// (`settled`). The view keeps the document's pages until the diff's first
// page comes, then shows the diff's pages as they come, a page not exact
// marked, and the diff's own once its build is in.
test("a diff's pages streamed into a view that showed the document's", async () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  let emit!: (e: unknown) => void;
  // (what the watch answers `pages` with: the pages shown, those streamed over them)
  let shown: { pages: string[]; inexact: number[] } = { pages: [], inexact: [] };
  const core = {
    request: async (r: { op: string }) => (r.op === "pages" ? { ok: true, json: shown } : { ok: false }),
    onEvent: (cb: (e: unknown) => void) => (emit = cb),
  };
  const laid: { hashes: string[]; previews: string[] }[] = [];
  const sink = new Proxy(
    { layout: (hs: string[], pv: Set<string>) => laid.push({ hashes: [...hs], previews: [...pv] }) },
    { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) },
  );
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, remote: { source: () => undefined } });
  const w = s as unknown as { opened: boolean; hashes: string[]; chain: Promise<unknown> };
  w.opened = true;
  w.hashes = ["d0", "d1", "d2"];
  // (the diff shown, nothing typeset yet: the document's pages kept)
  emit({ event: "settled", since_ms: null });
  await w.chain;
  assert.deepEqual(laid, []);
  // (its pages as they ship: shown, the one not exact marked)
  emit({ event: "page", k: 0, hash: "x0", pages: 1, exact: true });
  emit({ event: "page", k: 1, hash: "x1", pages: 2, exact: false });
  assert.deepEqual(laid, [
    { hashes: ["x0"], previews: [] },
    { hashes: ["x0", "x1"], previews: ["x1"] },
  ]);
  // (its build in: its own pages)
  shown = { pages: ["f0", "f1", "f2"], inexact: [] };
  emit({ event: "settled", since_ms: null });
  await w.chain;
  assert.deepEqual(laid.at(-1), { hashes: ["f0", "f1", "f2"], previews: [] });
  assert.deepEqual(w.hashes, ["f0", "f1", "f2"]);
});

// `phitex watch`'s pages streamed and taken back (`withdrawn`, spec §2.1c):
// an edit took the last page out, its page streamed before its run was
// refuted. The view shows the pages the watch has now (its `pages` answer),
// not the page taken back, as soon as it is told, before the build is in.
test("a streamed page withdrawn: the view shows the watch's pages again, the page past the end gone", async () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  let emit!: (e: unknown) => void;
  let shown: { pages: string[]; inexact: number[] } = { pages: ["b0", "b1"], inexact: [] };
  const core = {
    request: async (r: { op: string }) => (r.op === "pages" ? { ok: true, json: shown } : { ok: false }),
    onEvent: (cb: (e: unknown) => void) => (emit = cb),
  };
  const laid: string[][] = [];
  const sink = new Proxy(
    { layout: (hs: string[]) => laid.push([...hs]) },
    { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) },
  );
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, remote: { source: () => undefined } });
  const w = s as unknown as { opened: boolean; hashes: string[]; chain: Promise<unknown> };
  w.opened = true;
  w.hashes = ["b0", "b1"];
  emit({ event: "building", on: true });
  // (page 1 streamed over the build's, and a page 2 past its end)
  emit({ event: "page", k: 1, hash: "s1", pages: 2, exact: true });
  emit({ event: "page", k: 2, hash: "s2", pages: 3, exact: true });
  assert.deepEqual(laid.at(-1), ["b0", "s1", "s2"]);
  // (page 2 taken back: none there, page 1's streamed one still stands)
  shown = { pages: ["b0", "s1"], inexact: [] };
  emit({ event: "withdrawn", k: 2, pages: 2 });
  await w.chain;
  assert.deepEqual(laid.at(-1), ["b0", "s1"]);
  // (page 1 taken back too: the build's page 1 again)
  shown = { pages: ["b0", "b1"], inexact: [] };
  emit({ event: "withdrawn", k: 1, pages: 2 });
  await w.chain;
  assert.deepEqual(laid.at(-1), ["b0", "b1"]);
  assert.deepEqual(w.hashes, ["b0", "b1"]);
});

// A build that shipped no page (an error at its start) leaves the last one's
// on the view, and the next one's are streamed over them: its first pages
// were laid out as all there are, 15 pages cut to 2 until it was in.
test("pages streamed after a build with none come over the pages still shown", async () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  let emit!: (e: unknown) => void;
  const doc = Array.from({ length: 15 }, (_, k) => `b${k}`);
  let shown: string[] = doc;
  const core = {
    request: async (r: { op: string }) => (r.op === "pages" ? { ok: true, json: { pages: shown, inexact: [] } } : { ok: false }),
    onEvent: (cb: (e: unknown) => void) => (emit = cb),
  };
  const laid: string[][] = [];
  const sink = new Proxy(
    { layout: (hs: string[]) => laid.push([...hs]) },
    { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) },
  );
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, remote: { source: () => undefined } });
  const w = s as unknown as { opened: boolean; chain: Promise<unknown> };
  w.opened = true;
  emit({ event: "settled", ms: 10 });
  await w.chain;
  assert.equal(laid.at(-1)!.length, 15);
  shown = [];
  emit({ event: "settled", ms: 10 });
  await w.chain;
  emit({ event: "page", k: 0, hash: "s0", pages: 1, exact: true });
  emit({ event: "page", k: 1, hash: "s1", pages: 2, exact: true });
  assert.deepEqual(laid.at(-1), ["s0", "s1", ...doc.slice(2)]);
  // (the build in: as many as it has)
  shown = ["n0", "n1"];
  emit({ event: "settled", ms: 10 });
  await w.chain;
  assert.deepEqual(laid.at(-1), ["n0", "n1"]);
});

// `phitex watch`'s status: busy from the `building` event to its end, and
// only so. A progress record or a page after the build was in (a fetch's, a
// worker's last page, Compare's diff built in the background, which says no
// `settled`) put "Typesetting…" back on with nothing to take it off: the
// view typesetting for ever, the CLI's build long done.
test("the watch's busy is its building events', not a late progress record's", async () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  let emit!: (e: unknown) => void;
  const core = {
    request: async (r: { op: string }) => (r.op === "pages" ? { ok: true, json: { pages: ["p0"], inexact: [] } } : { ok: false }),
    onEvent: (cb: (e: unknown) => void) => (emit = cb),
  };
  const busy: boolean[] = [];
  const sink = new Proxy(
    { busy: (on: boolean) => busy.push(on) },
    { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) },
  );
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, remote: { source: () => undefined } });
  const w = s as unknown as { opened: boolean; hashes: string[]; chain: Promise<unknown> };
  w.opened = true;
  w.hashes = ["p0"];
  const now = () => busy.at(-1) ?? false;
  emit({ event: "building", on: true });
  emit({ event: "progress", pass: 1, pages: 1, phase: "typesetting" });
  emit({ event: "page", k: 0, hash: "p0", pages: 1, exact: true });
  assert.equal(now(), true);
  emit({ event: "settled", since_ms: null, ms: 10 });
  emit({ event: "building", on: false });
  assert.equal(now(), false);
  // (after the build: a fetch's record, a late page, Compare's diff typesetting)
  emit({ event: "progress", phase: "fetching", pack: "x.sty", name: "x" });
  emit({ event: "progress", pass: 1, pages: 2, phase: "typesetting" });
  emit({ event: "page", k: 0, hash: "p0", pages: 1, exact: true });
  emit({ event: "superseded" });
  await w.chain;
  assert.equal(now(), false, `busy: ${busy}`);
  // (Compare's diff built: its own building events, no settled)
  emit({ event: "building", on: true });
  assert.equal(now(), true);
  emit({ event: "building", on: false });
  assert.equal(now(), false);
});

// The core tells each pack it fetches twice, asked and arrived, with the
// build's packs done and asked so far (progress.rs, Meter::fetch). The
// arrival was read as one more ask: a build's last pack stayed loading after
// the build was in, the status "Fetching packages… · 1 fetched" for ever (a
// \ref undefined, its bold ?? the first use of cmbx10.pfb).
test("the watch's fetches: each pack's ask, then its arrival, none left loading", async () => {
  const host: EditorHost = { loadProject: async () => ({}), onOpen: () => undefined, onChanges: () => undefined };
  let emit!: (e: unknown) => void;
  const core = {
    request: async (r: { op: string }) => (r.op === "pages" ? { ok: true, json: { pages: ["p0"], inexact: [] } } : { ok: false }),
    onEvent: (cb: (e: unknown) => void) => (emit = cb),
  };
  const told: { loading: string[]; done?: string[] }[] = [];
  const sink = new Proxy({ packages: (p: { loading: string[]; done?: string[] }) => told.push(p) }, { get: (t, p) => (t as Record<string | symbol, unknown>)[p] ?? (() => undefined) });
  const s = new PreviewSession(host, core as never, sink as never, { schedule: () => undefined, remote: { source: () => undefined } });
  const w = s as unknown as { opened: boolean; hashes: string[]; chain: Promise<unknown> };
  w.opened = true;
  w.hashes = ["p0"];
  // (a cold build's: each arrival a download, as the watch's record says)
  const fetch = (name: string, pack: string, done: number, total: number, downloaded = false) => emit({ event: "progress", phase: "fetching", pass: 1, pages: 0, name, pack, done, total, ...(downloaded ? { downloaded } : {}) });
  // (build 5 of the watch test, as the watch sent it)
  emit({ event: "building", on: true });
  fetch("cmbx10.pfb", "amsfonts.cold-e28c106a5321", 0, 1);
  assert.deepEqual(told.at(-1)!.loading, ["cmbx10.pfb"]);
  fetch("cmbx10.pfb", "amsfonts.cold-e28c106a5321", 1, 1, true);
  assert.deepEqual(told.at(-1)!.loading, []);
  assert.deepEqual(told.at(-1)!.done, ["cmbx10.pfb"]);
  emit({ event: "settled", since_ms: null, ms: 10 });
  emit({ event: "building", on: false });
  // (the next build counts from none; two asked at once, arriving out of order)
  fetch("a.sty", "a-1", 0, 1);
  fetch("b.sty", "b-1", 0, 2);
  assert.deepEqual(told.at(-1)!.loading, ["a.sty", "b.sty"]);
  fetch("b.sty", "b-1", 1, 2, true);
  assert.deepEqual(told.at(-1)!.loading, ["a.sty"]);
  fetch("a.sty", "a-1", 2, 2, true);
  assert.deepEqual(told.at(-1)!.loading, []);
  assert.deepEqual(told.at(-1)!.done, ["cmbx10.pfb", "b.sty", "a.sty"]);
  // (a build after one of a single pack: its ask, done back to none, is an ask)
  fetch("c.sty", "c-1", 0, 1);
  assert.deepEqual(told.at(-1)!.loading, ["c.sty"]);
  fetch("c.sty", "c-1", 1, 1, true);
  assert.deepEqual(told.at(-1)!.loading, []);
  await w.chain;
});

test("a clean rebuild opens the project's files as they are: one removed or renamed is not opened again", async () => {
  const project: Record<string, string> = { "main.tex": "\\input part\n\\bye\n", "part.tex": "part\n", "old.tex": "old\n" };
  const host: EditorHost = { loadProject: async () => ({ ...project }), onOpen: () => {}, onChanges: () => {} };
  const opens: Record<string, string>[] = [];
  const core = {
    request: async (r: { op: string; files?: Record<string, string> }) => (r.op === "open" && opens.push(r.files!), { ok: true, json: { pages: 1, pending: 0, build_ms: 1 } }),
  };
  const sink = new Proxy({}, { get: () => () => undefined });
  const s = new PreviewSession(host, core as never, sink as never, { checkEveryMs: 0, schedule: () => undefined, now: () => 0 });
  await s.start();
  assert.ok("old.tex" in opens.at(-1)!);
  // (old.tex deleted, part.tex edited: the files as the host has them now)
  await s.clean({ "main.tex": "\\input part\n\\bye\n", "part.tex": "part two\n" });
  const tex = Object.keys(opens.at(-1)!).filter((f) => f.endsWith(".tex")).sort();
  assert.deepEqual(tex, ["main.tex", "part.tex"]);
  assert.equal(opens.at(-1)!["part.tex"], "part two\n");
});

// Issue #57: one editor transaction of 96 ranges (a paste over every line,
// as Bad Apple's frames are given in Overleaf). Each range went as its own
// `edit`, each awaited before the next, so the core held one at a time and
// built each: 96 builds, the page painted row by row. One request now, the
// core's text the editor's, its queued build waited for (`settled`) and
// timed, one build counted.
test("a transaction of 96 ranges reaches the core as one edit, built once", async () => {
  let open!: (f: string, t: string) => void;
  let change!: (f: string, es: Edit[], len?: number) => void;
  const host: EditorHost = { loadProject: async () => ({}), onOpen: (cb) => (open = cb), onChanges: (cb) => (change = cb) };
  const rows = Array.from({ length: 96 }, (_, i) => `\\row{${i}}{${".".repeat(32)}}`);
  const before = `\\begin{document}\n${rows.join("\n")}\n\\end{document}\n`;
  let core = before;
  let emit!: (e: unknown) => void;
  const edits: { start: number; end: number; text: string; page: number }[] = [];
  const request = async (r: { op: string; start: number; end: number; text: string; page: number }) => {
    if (r.op !== "edit") return { ok: true, json: {} };
    edits.push(r);
    core = core.slice(0, r.start) + r.text + core.slice(r.end);
    // (the core's answer at once, its build's end said after)
    setTimeout(() => emit({ event: "settled", ms: 20, ran: 1, kept: 0, passes: 1 }), 1);
    return { ok: true, json: { queued: true, pages: 1 } };
  };
  const sink = new Proxy({}, { get: () => () => undefined });
  const s = new PreviewSession(host, { request, onEvent: (cb: (e: unknown) => void) => (emit = cb) } as never, sink as never, { schedule: () => undefined });
  const w = s as unknown as { opened: boolean; queued: unknown };
  open("main.tex", before);
  w.opened = true;
  // (CodeMirror's ranges applied in order: each at its place after the ones before)
  const es: Edit[] = [];
  let editor = before;
  let at = 0;
  for (let i = 0; i < rows.length; i++) {
    const from = editor.indexOf(".".repeat(32), at);
    const e = { from, to: from + 32, text: (i % 3 ? "#" : ".").repeat(32) };
    es.push(e);
    editor = editor.slice(0, e.from) + e.text + editor.slice(e.to);
    at = from + 32;
  }
  change("main.tex", es, editor.length);
  await s.flush();
  assert.equal(edits.length, 1, "one edit request");
  assert.equal(s.builds, 1, "one build");
  assert.equal(s.keystrokes, 96);
  assert.equal(edits[0].page, 0, "the page asked with it");
  assert.equal(core, editor, "the core's text is the editor's");
  assert.equal(s.text("main.tex"), editor);
  assert.equal(w.queued, null, "its build's settled timed it");
});

// An edit given while the send loop lays its pages out (after its last look
// at the batches) is not that loop's: flush() then is the loop's end, before
// the edit is even sent; built() is every edit given built. Compare's marks
// of the diff's pages waited on flush(): a look given as the last one's pages
// were laid out (Hide deletions turned on and off again at once) had its
// marks read from the build before it, kept as its own, and a right-click on
// the pages found no change, or another (changes.json, CI's runner).
test("built() waits for an edit given while the send loop lays its pages out; flush() does not", async () => {
  let open!: (f: string, t: string) => void;
  let change!: (f: string, es: Edit[], len?: number) => void;
  const host: EditorHost = { loadProject: async () => ({}), onOpen: (cb) => (open = cb), onChanges: (cb) => (change = cb) };
  let core = "one two three\n";
  let emit!: (e: unknown) => void;
  const edits: string[] = [];
  let laying!: () => void, laid!: () => void;
  const layingOut = new Promise<void>((r) => (laying = r));
  const gate = new Promise<void>((r) => (laid = r));
  let pagesAsked = 0;
  const request = async (r: { op: string; start: number; end: number; text: string }) => {
    if (r.op === "pages") {
      // (the loop's own last layout, after its build's (send's): let through only once the test lets it)
      if (pagesAsked++ === 1) (laying(), await gate);
      return { ok: true, json: {} };
    }
    if (r.op !== "edit") return { ok: true, json: {} };
    edits.push(r.text);
    core = core.slice(0, r.start) + r.text + core.slice(r.end);
    setTimeout(() => emit({ event: "settled", ms: 20, ran: 1, kept: 0, passes: 1 }), 1);
    return { ok: true, json: { queued: true, pages: 1 } };
  };
  const sink = new Proxy({}, { get: () => () => undefined });
  const s = new PreviewSession(host, { request, onEvent: (cb: (e: unknown) => void) => (emit = cb) } as never, sink as never, { schedule: () => undefined });
  (s as unknown as { opened: boolean }).opened = true;
  open("main.tex", "one two three\n");
  change("main.tex", [{ from: 4, to: 7, text: "TWO" }], 14);
  void s.flush();
  await layingOut;
  // (given now: the loop past its last look, laying the first build's pages out)
  change("main.tex", [{ from: 8, to: 13, text: "THREE" }], 14);
  const viaFlush = s.flush().then(() => edits.length);
  const viaBuilt = s.built().then(() => edits.length);
  laid();
  assert.equal(await viaFlush, 1, "flush(): the loop's end, the second edit not sent");
  assert.equal(await viaBuilt, 2, "built(): the second edit sent and built too");
  assert.equal(core, "one TWO THREE\n");
});

// Issue #86: an edit whose net change is empty. The core's text stays as
// its last build took it, so nothing is built and the build's end the send
// loop waits for never came: every edit after it stayed queued for good
// (Overleaf: `}` typed over the `}` the editor had inserted, "Built" said
// and the pages still). Each kind, then an edit after it.
const empties: [string, (text: string) => Edit[]][] = [
  ["a character replaced by itself", (t) => [{ from: t.indexOf("}"), to: t.indexOf("}") + 1, text: "}" }]],
  ["an insert and its deletion", () => [{ from: 3, to: 3, text: "xy" }, { from: 3, to: 5, text: "" }]],
  ["a deletion and its insert, apart", (t) => [{ from: 0, to: 1, text: "" }, { from: 9, to: 9, text: "q" }, { from: 9, to: 10, text: "" }, { from: 0, to: 0, text: t[0] }]],
  ["the whole file replaced by the same text", (t) => [{ from: 0, to: t.length, text: t }]],
  ["two cursors, each a replacement by itself", (t) => [{ from: 0, to: 1, text: t[0] }, { from: 8, to: 9, text: t[8] }]],
  ["nothing replaced by nothing", () => [{ from: 4, to: 4, text: "" }]],
];
for (const [name, make] of empties)
  test(`${name}: nothing to build, and the edit after it is built`, async () => {
    let open!: (f: string, t: string) => void;
    let change!: (f: string, es: Edit[], len?: number) => void;
    const host: EditorHost = { loadProject: async () => ({}), onOpen: (cb) => (open = cb), onChanges: (cb) => (change = cb) };
    const before = "\\emph{ab} one two\n";
    let core = before;
    let emit!: (e: unknown) => void;
    const request = async (r: { op: string; start: number; end: number; text: string }) => {
      if (r.op !== "edit") return { ok: true, json: {} };
      const now = core.slice(0, r.start) + r.text + core.slice(r.end);
      // (a core that says no end for a change that leaves its text as it was, as 1.0.5's did)
      if (now !== core) setTimeout(() => emit({ event: "settled", ms: 20, ran: 1, kept: 0, passes: 1 }), 1);
      core = now;
      return { ok: true, json: { queued: true, pages: 1 } };
    };
    const sink = new Proxy({}, { get: () => () => undefined });
    const s = new PreviewSession(host, { request, onEvent: (cb: (e: unknown) => void) => (emit = cb) } as never, sink as never, { schedule: () => undefined });
    (s as unknown as { opened: boolean }).opened = true;
    open("main.tex", before);
    change("main.tex", make(before), before.length);
    const ends = () => Promise.race([s.flush().then(() => true), new Promise((r) => setTimeout(() => r(false), 500))]);
    assert.equal(await ends(), true, "the send loop ends");
    assert.equal(s.builds, 0, "no build asked");
    const at = before.indexOf(" one");
    change("main.tex", [{ from: at, to: at, text: " more" }], before.length + 5);
    assert.equal(await ends(), true, "the edit after it is sent and its build ends");
    assert.equal(core, "\\emph{ab} more one two\n");
    assert.equal(s.text("main.tex"), core);
    assert.equal(s.builds, 1);
  });

// One range that changes the text beside one that does not (two cursors, one
// typing over the same character): the change alone is sent.
test("two cursors, one a replacement by itself: the other's change is sent", () => {
  const b = new Batch("ab cd\n");
  b.push({ from: 0, to: 1, text: "a" });
  b.push({ from: 3, to: 4, text: "X" });
  assert.deepEqual(b.take(), { start: 3, end: 4, text: "X" });
  b.push({ from: 0, to: 0, text: "z" });
  assert.deepEqual(b.take(), { start: 0, end: 0, text: "z" });
});
