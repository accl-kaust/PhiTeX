// Changes' Diff where the core runs in the browser (Overleaf, VS Code's
// builtin engine, the web demo): two versions' files diffed by PhiTeX's
// latexdiff (diff.ts, run by the core's host: its `latexdiff` op), the
// marked-up document typeset by a session of its own, so the editor's stays
// warm, on the transport the host gives (Overleaf's: another document of the
// editor's own core, its format and packs there already); one panel shows
// either (gated sinks). The marked-up document is opened as the editor's
// main file, the same job, each file the diff read given its own marked-up
// text (diff.ts's diffTexts, latexdiff's output split back into the files):
// a core that keeps the editor's persisted graph starts the diff's build
// from the editor's build, an edit of the paragraphs the markup changed, as
// `phitex watch`'s Compare forks the document's session.
// Against the editor's text, each edit is diffed again, 400 ms after the
// last, and goes in as an edit of the marked-up document. Where versions
// come from (Overleaf's history, history.ts; a git revision) and how a file
// is saved are the host's (CompareHost); the popover is changes.ts's.

import { fileStem, jobOf } from "./filename.ts";
import { diffFlatAt, diffPlace, diffSource, diffSplitAt, diffTexts, type DiffChange, type DiffMarkup, type DiffOut, type DiffSubtype } from "./diff.ts";
import { DIFF_COLORS, type ChangesDiffLook, type ChangesRunner, type DiffMark } from "./changes.ts";
import { byteOffset, charOffset } from "./edits.ts";
import { PreviewSession, type CoreTransport, type EditorHost, type Options, type PreviewSink, type Status } from "./session.ts";
import type { Diagnostic } from "./diagnostics.ts";
import type { Glyph } from "./sync.ts";


/**
 * A sink that paints only while `on()`: two sessions, one panel (the
 * editor's and a compare's), the one not shown keeping its pages warm.
 * `drop`: calls never passed on (a compare's jumps to source: its source
 * is the marked-up document, not a project file).
 */
export function gate(sink: PreviewSink, on: () => boolean, drop: string[] = []): PreviewSink {
  return new Proxy(sink, {
    get(t, k, r) {
      const v = Reflect.get(t, k, r);
      if (typeof v !== "function") return v;
      return (...a: unknown[]) => (on() && !drop.includes(String(k)) ? v.apply(t, a) : undefined);
    },
  });
}

/**
 * The marked-up document's problems at the user's own lines: each one at
 * a place of a file the build read (`given`: the marked-up texts it was
 * given, by name, diffTexts'; by its bytes where the build gave them, else
 * its line and column), in the flat marked-up text `d.tex` (diffFlatAt;
 * `file`, the main file's name), taken through the diff's map (diffSource)
 * to the user's file and line, its excerpt that line's text; one in the
 * markup's own definitions (no run of the user's text before it) has no
 * place. `texts`: the user's files (the version diffed to). Before, the
 * Diff listed "main.tex:161", a line of diff.tex the user's main.tex did
 * not have.
 */
export function diffDiagnostics(ds: readonly Diagnostic[], d: DiffOut, file: string, texts: (f: string) => string | undefined, given: Record<string, string> = { [file]: d.tex }): Diagnostic[] {
  const enc = new TextEncoder(), dec = new TextDecoder();
  // (byte offset of line `n` (1-based), column `c` (1-based, characters), in the marked-up text `tex` of a file)
  const at = (tex: Uint8Array, n: number, c: number): number => {
    let i = 0;
    for (let k = 1; k < n && i < tex.length; k++) {
      const j = tex.indexOf(10, i);
      if (j < 0) return tex.length;
      i = j + 1;
    }
    const e = tex.indexOf(10, i);
    const line = dec.decode(tex.subarray(i, e < 0 ? tex.length : e));
    return i + enc.encode([...line].slice(0, Math.max(0, c - 1)).join("")).length;
  };
  const bytes = new Map<string, Uint8Array>();
  return ds.map((x) => {
    const p = x.problem;
    const g = x.file !== undefined ? given[x.file] : undefined;
    if (g === undefined || !x.file || !x.line) return x;
    let tex = bytes.get(x.file);
    if (!tex) bytes.set(x.file, (tex = enc.encode(g)));
    // (its bytes where the build gave a range of them; an empty one, [0, 0], is none; in the flat text)
    const flat = (b: number | null) => (b === null ? null : diffFlatAt(d, file, x.file!, b));
    const from = flat(p?.range && p.range[1] > p.range[0] ? p.range[0] : at(tex, x.line, p?.col ?? 1));
    const a = from === null ? null : diffSource(d, from);
    const text = a ? texts(a.file) : undefined;
    if (!a || text === undefined) {
      // (in latexdiff's own markup: no line of the user's)
      return { ...x, file: undefined, line: undefined, problem: p && { ...p, file: null, line: null, col: null, excerpt: null, range: undefined } };
    }
    const src = enc.encode(text);
    const s0 = src.lastIndexOf(10, a.at - 1) + 1;
    const e0 = src.indexOf(10, a.at);
    const lineText = dec.decode(src.subarray(s0, e0 < 0 ? src.length : e0));
    let line = 1;
    for (let i = 0; i < s0; i++) if (src[i] === 10) line++;
    const col = dec.decode(src.subarray(s0, a.at)).length;
    const last = p?.range && p.range[1] > p.range[0] ? flat(p.range[1] - 1) : null;
    const b = last === null ? null : diffSource(d, last);
    const end = b && b.file === a.file && b.at >= a.at && b.at < s0 + lineText.length + 1 ? b.at + 1 : a.at + (p?.excerpt?.len ?? 0);
    const len = Math.max(0, Math.min(dec.decode(src.subarray(a.at, Math.min(end, src.length))).length, lineText.length - col));
    return {
      ...x,
      file: a.file,
      line,
      problem: p && { ...p, file: a.file, line, col: col + 1, range: [a.at, a.at + enc.encode(lineText.slice(col, col + len)).length], excerpt: { text: lineText, start: col, len } },
    };
  });
}

/** A compare's files: the marked-up document as `main` (diff.ts made it), the project's other files as the editor has them, nothing live. */
export class DiffHost implements EditorHost {
  private readonly tex: Record<string, string>;
  private readonly main: string;
  constructor(tex: Record<string, string>, main: string) {
    [this.tex, this.main] = [tex, main];
  }
  loadProject() {
    return Promise.resolve(this.tex);
  }
  mainFile() {
    return this.main;
  }
  onOpen() {}
  onChanges() {}
  ready() {}
}

/** What a compare needs of its host. */
export interface CompareHost<V> {
  /** The editor's session (its texts, main file and pages) and its transport (the `latexdiff` op). */
  session(): PreviewSession;
  core: CoreTransport;
  /** Called at each of the editor's edits. */
  onChanges(cb: () => void): void;
  /** Version `v`'s text files, by path (`say`: what it is doing, "Fetching version 42…", `done` of `total` where it counts). */
  files(v: V, say: (busy: string, done?: number, total?: number) => void): Promise<Record<string, string>>;
  /** A transport for the marked-up document's session (another document of the editor's core, or a core of its own), connected, the project's binary files given. */
  connect(): Promise<CoreTransport & { close(): void }>;
  /** The marked-up document's sink, painting while `on()` (gate it). */
  sink(on: () => boolean): PreviewSink;
  /** The editor at [from, to) of `file` (UTF-16), the focus kept on the page. */
  goto(file: string, from: number, to: number): void;
  save(bytes: BlobPart, type: string, name: string): void;
  /** The document's name where its PDF has no title (Overleaf's project name; none: the main file's job). */
  docName?(): string;
  msg(text: string, err?: boolean, shown?: boolean): void;
  /** The marked-up document's session's options (the editor's). */
  options: Partial<Options>;
}

/** The look as phitex-diff's request takes it: UNDERLINE, the preset's colours, the viewer's styles (Hide deletions: deleted text not shown). */
export function diffStyle(l: ChangesDiffLook, hide: boolean): { markup: DiffMarkup; subtype: DiffSubtype; add_color: string; del_color: string; ins_style: string; del_style: string; fig_style: string } {
  const [add, del] = DIFF_COLORS[l.colors] ?? DIFF_COLORS.blue;
  // (change bars: latexdiff's classic marks with them, underlined and struck)
  return { markup: l.bars ? "culinechbar" : "underline", subtype: "safe", add_color: add, del_color: del, ins_style: l.ins, del_style: hide ? "hide" : l.del, fig_style: l.fig };
}

/**
 * A compare between two versions (`to` null: the editor's text), the
 * marked-up document typeset by a session of its own; Changes' Diff drives
 * it (ChangesRunner, with the host mapping its versions' ids).
 */
export class Compare<V> {
  /** Which the panel shows: the diff (the marked-up document's pages) or the current version. */
  showing: "diff" | "current" = "current";
  /** Whether the diff's pages are wanted in view (Changes' Diff on): a diff typeset meanwhile shows only if so. */
  private want = false;
  private unopened: (() => void) | null = null;
  /**
   * The start that counts: each start takes the next, a stop too. A start
   * whose turn has gone (stopped, or another asked) ends at its next step,
   * nothing of it kept: before, a compare stopped while its version was
   * still being fetched made its session all the same when the fetch came,
   * the diff's pages shown again (the diff still wanted) with nothing
   * compared, and the editor's pages, gated, never came back, its edits
   * typeset but not shown.
   */
  private turn = 0;
  /**
   * The compare's session, its transport, the versions, the diff, the name
   * the marked-up main file has there (the editor's main file's), and the
   * marked-up texts given to it by name (diffTexts: each file of the new
   * version the diff read, its own marked-up text).
   */
  private c: { session: PreviewSession; transport: CoreTransport & { close(): void }; base: Record<string, string>; neu: Record<string, string> | null; d: DiffOut; file: string; given: Record<string, string> } | undefined;
  private h: CompareHost<V>;
  private counted: ((c: DiffChange[]) => void) | undefined;
  private look: ChangesDiffLook = { colors: "blue", ins: "wavy", del: "strike", fig: "side" };
  private hide = false;

  constructor(h: CompareHost<V>) {
    this.h = h;
    let again: ReturnType<typeof setTimeout> | undefined;
    h.onChanges(() => {
      // (against the editor's text only: two past versions do not move)
      if (!this.c || this.c.neu) return;
      clearTimeout(again);
      again = setTimeout(() => void this.rediff(), 400);
    });
  }

  /** Diffed again (an edit, a new look): the marked-up document's session given the new text. */
  private async rediff(): Promise<void> {
    const c = this.c;
    const d = c && (await this.diffOf(c.base, c.neu).catch(() => null));
    if (!d || this.c !== c) return;
    this.give(c, d);
    this.counted?.(d.changes);
  }

  /**
   * Diff `d` given to the compare's session: each file's marked-up text
   * (diffTexts) as an edit of the one it has, so that its build runs what
   * the markup changed there; a file given before and not now (the diff no
   * longer split) its own text again.
   */
  private give(c: NonNullable<Compare<V>["c"]>, d: DiffOut): void {
    const given = diffTexts(d, c.file);
    const own = c.neu ?? this.h.session().texts();
    for (const f of Object.keys(c.given)) if (!(f in given) && own[f] !== undefined) c.session.sync(f, own[f]);
    for (const [f, t] of Object.entries(given)) c.session.sync(f, t);
    c.d = d;
    c.given = given;
  }

  /** The marked-up text last made (dev: a scenario reads it). */
  tex(): string | null {
    return this.c?.d.tex ?? null;
  }

  restyle(l: ChangesDiffLook, hide: boolean): void {
    this.look = l;
    this.hide = hide;
    void this.rediff();
  }

  /** The session the panel shows: the compare's while its diff is in view. */
  shown(): PreviewSession {
    return (this.showing === "diff" && this.c?.session) || this.h.session();
  }

  /** Whether the editor's session paints (its sink's gate). */
  editorShown = () => this.showing !== "diff";

  private async diffOf(old: Record<string, string>, neu: Record<string, string> | null): Promise<DiffOut> {
    const s = this.h.session();
    const r = await this.h.core.request({ op: "latexdiff", req: { old, new: neu ?? s.texts(), main: s.main ?? "main.tex", ...diffStyle(this.look, this.hide) } });
    if (!r.ok) throw new Error(r.error ?? "latexdiff failed");
    if ("error" in r.json) throw new Error(r.json.error);
    return r.json as DiffOut;
  }

  /** The downloads' stem: the document's title, else the host's name for it, else its job's (filename.ts). */
  private async base(): Promise<string> {
    const s = this.h.session();
    return fileStem(await s.title(), this.h.docName?.() ?? jobOf(s.main));
  }

  /** Version `from` diffed against `to` (null: the editor's text), in `look`: its changes; `count` as edits change them. */
  async start(from: V, to: V | null, look: ChangesDiffLook, hide: boolean, say: (busy: string, done?: number, total?: number) => void, count: (c: DiffChange[]) => void): Promise<DiffChange[]> {
    const turn = ++this.turn;
    const gone = () => turn !== this.turn;
    this.counted = count;
    this.look = look;
    this.hide = hide;
    const old = await this.h.files(from, say);
    if (gone()) return [];
    const neu = to === null ? null : await this.h.files(to, say);
    if (gone()) return [];
    say("Comparing…");
    const d = await this.diffOf(old, neu);
    if (gone()) return [];
    // (the session kept from the last compare, its marked-up text synced: no new transport, no new start)
    if (this.c) {
      this.c.base = old;
      this.c.neu = neu;
      this.give(this.c, d);
      this.showing = this.want ? "diff" : "current";
      if (this.want) void this.c.session.resync();
      return d.changes;
    }
    const t = await this.h.connect();
    if (gone()) return (t.close(), []);
    // (a jump to source from the diff's pages, a double-click or a
    // selection, is at the marked-up text: taken to the user's file
    // through the diff's map, before the host's gate drops it)
    const sink = this.h.sink(() => this.showing === "diff");
    // (its problems, at the user's own lines through the same map)
    const mapped = new Proxy(sink, {
      get: (o, k, r) =>
        k === "goto"
          ? (f: string, from: number, to: number) => this.toSource(f, from, to)
          : k === "status"
            ? (st: Status) => o.status(this.c ? { ...st, diagnostics: st.diagnostics && diffDiagnostics(st.diagnostics, this.c.d, this.c.file, (f) => (this.c?.neu ?? this.h.session().texts())[f], this.c.given) } : st)
            : Reflect.get(o, k, r),
    });
    // (the marked-up document as the editor's: its main file the editor's, the project's
    // other files beside it, the editor's job, so that a core that keeps the editor's
    // persisted graph starts from the editor's build; each file the diff read given its
    // own marked-up text (diffTexts, as `phitex watch`'s Compare gives them), so that
    // the build is an edit of the files the markup changed: the definitions after
    // \begin{document}, the marked paragraphs. The flat text as the main file (each
    // \input file inlined) was another main file from its body on, built again whole:
    // a 9-page paper in 5 files, 3 paragraphs changed, ran 412 nodes against its clean
    // build's 349, and 97 now. (The definitions built first on their own, as the watch
    // primes its fork, cost a build more here and ran no fewer nodes.) A double-click on
    // its pages, in the session's remote mode (the host's), taken to the user's file
    // through the diff's map)
    const file = this.h.session().main ?? "main.tex";
    const given = diffTexts(d, file);
    const first = { ...this.h.session().texts(), ...(neu ?? {}), ...given };
    const o = this.h.options;
    const remote = o.remote && { source: (f: string, a: number, b: number) => this.fromBuilt(f, a, b) };
    const s = new PreviewSession(new DiffHost(first, file), t, mapped, remote ? { ...o, remote } : o);
    this.c = { session: s, transport: t, base: old, neu, d, file, given };
    // (in remote mode a build's end is told, not answered: its status asked then, as the
    // editor's host does for the editor's, so the last pack fetched is not left loading)
    if (remote) t.onEvent?.((e) => void (e.event === "settled" && this.c?.session === s && (s as unknown as { core: CoreTransport }).core.request({ op: "status" })));
    this.showing = this.want ? "diff" : "current";
    // (the marked-up document is another one: never the current version's pages as its "last complete render")
    // (typeset out of view: the opening when it first comes into view)
    this.unopened = this.want ? null : () => mapped.opening?.();
    if (this.want) mapped.opening?.();
    say("Typesetting the diff…");
    await s.start();
    // (stopped meanwhile: its transport closed, nothing more asked of it (a main set would open the document again))
    if (this.c?.session !== s) return [];
    // (remote mode joins, as the editor's does: its files then given, its main set, which opens it;
    // the text the last diff made, a later start's or an edit's synced meanwhile)
    if (remote) {
      s.refresh({ ...first, ...this.c.given });
      await s.setMain(file);
    }
    return gone() ? [] : d.changes;
  }

  /** [from, to) of file `f` of the marked-up document's build (UTF-16): the editor at its source in the user's file. */
  private toSource(f: string, from: number, to: number): void {
    const t = this.c?.given[f.replace(/^\.\//, "")];
    if (t === undefined) return;
    this.fromBuilt(f, byteOffset(t, from), byteOffset(t, Math.max(from, to - 1)) + (to > from ? 1 : 0));
  }

  /** [a, b) of file `f` of the marked-up document's build (bytes): the editor at its source in the user's file, through the flat marked-up text. */
  private fromBuilt(f: string, a: number, b: number): void {
    const c = this.c;
    const x = c && diffFlatAt(c.d, c.file, f, a);
    if (x === null || x === undefined) return;
    const y = b > a ? diffFlatAt(c!.d, c!.file, f, b - 1) : null;
    this.toSourceBytes(x, y === null ? x : y + 1);
  }

  /** Byte `out` of the flat marked-up text as a place of the marked-up document's build: its file, and UTF-16 there. */
  private built(out: number): { file: string; pos: number } | null {
    const c = this.c;
    const p = c ? diffSplitAt(c.d, c.file, out) : null;
    const t = p ? c!.given[p.file] : undefined;
    return p && t !== undefined ? { file: p.file, pos: charOffset(t, p.at) } : null;
  }

  /** [from, to) of the marked-up text (bytes): the editor at its source in the user's file. */
  private toSourceBytes(from: number, to: number): void {
    const d = this.c?.d;
    if (!d) return;
    const a = diffSource(d, from);
    const b = diffSource(d, Math.max(from, to - 1));
    if (!a) return;
    const t = this.h.session().text(a.file);
    if (t === undefined) return;
    const end = b && b.file === a.file && b.at >= a.at ? b.at + (to > from ? 1 : 0) : a.at;
    this.h.goto(a.file, charOffset(t, a.at), charOffset(t, end));
  }

  /**
   * The editor's cursor at `pos` (UTF-16) in `file`: on the pages shown,
   * the diff's (through its map) or the current version's.
   */
  follow(file: string, pos: number): void {
    const c = this.c, session = this.h.session();
    if (this.showing !== "diff" || !c) return session.follow(file, pos);
    const t = session.text(file);
    const out = t === undefined ? null : diffPlace(c.d, file, byteOffset(t, pos));
    const at = out === null ? null : this.built(out);
    if (at) c.session.follow(at.file, at.pos);
  }

  show(diff: boolean): void {
    this.want = diff;
    const w = diff && this.c ? "diff" : "current";
    if (w === this.showing) return;
    this.showing = w;
    if (w === "diff" && this.unopened) (this.unopened(), (this.unopened = null));
    void this.shown().resync();
  }

  goto(k: number): void {
    const c = this.c?.d.changes[k - 1];
    if (!c || !this.c) return;
    // (the editor at the change, in its file; the page at it, in the diff or the current version)
    const session = this.h.session();
    const t = session.text(c.new.file);
    if (t !== undefined && !this.c.neu) {
      const [from, to] = [charOffset(t, c.new.start), charOffset(t, c.new.end)];
      this.h.goto(c.new.file, from, to);
      if (this.showing === "current") void session.toPage(c.new.file, from);
    }
    const at = this.showing === "diff" ? this.built(c.out[0]) : null;
    if (at) void this.c.session.toPage(at.file, at.pos);
  }

  /** The editor at change `n` (from 1) in its file, against the editor's text (a past version's is nowhere to go). */
  source(n: number): void {
    const c = this.c?.d.changes[n - 1];
    const t = c && !this.c!.neu ? this.h.session().text(c.new.file) : undefined;
    if (c && t !== undefined) this.h.goto(c.new.file, charOffset(t, c.new.start), charOffset(t, c.new.end));
  }

  /**
   * The changes' places on page `k` of the diff's pages: the glyphs of
   * each change's markup there (by their origins in the marked-up text),
   * and those of its deleted part (`\DIFdelbegin` to `\DIFdelend`: a
   * caret, struck words). Of the pages built from the marked-up text last
   * given: asked as it is given (Changes asks every page's as the diff's
   * changes come), they wait for its build.
   */
  async marks(k: number): Promise<DiffMark[]> {
    const c = this.c;
    if (!c || this.showing !== "diff") return [];
    // (the text just given (give: a restyle, an edit) is still queued, its
    // build not even sent: the pages and their glyphs are the last build's,
    // of another marked-up text. Read then, a new look's marks were the old
    // look's glyphs placed in the new text (Caret only's carets, none: no
    // card on them), kept as the new changes' till they came again. The
    // session's edits sent and built first, its pages laid out: all of
    // them (built(), not flush(): a text given while the last build's pages
    // were laid out is not that build's, whose glyphs were read as its)
    await c.session.built();
    if (this.c !== c) return [];
    const d = c.d;
    const gs = await c.session.pageGlyphs(k);
    if (this.c !== c) return [];
    const bytes = new TextEncoder().encode(d.tex);
    const dec = new TextDecoder();
    // (each change's deleted parts, in the marked-up text's bytes)
    const dels = d.changes.map((x) => {
      const [a, b] = x.out, part = dec.decode(bytes.subarray(a, b)), out: [number, number][] = [];
      const at = (i: number) => a + new TextEncoder().encode(part.slice(0, i)).length;
      // (a range that starts inside its deleted part, after its \DIFdelbegin: that part from the range's start)
      const e0 = part.indexOf("\\DIFdelend"), b0 = part.indexOf("\\DIFdelbegin");
      if (e0 >= 0 && (b0 < 0 || e0 < b0)) out.push([a, at(e0)]);
      for (let i = part.indexOf("\\DIFdelbegin"); i >= 0; i = part.indexOf("\\DIFdelbegin", i + 1)) {
        const e = part.indexOf("\\DIFdelend", i);
        out.push([at(i), e < 0 ? b : at(e)]);
      }
      return out;
    });
    // (a deletion's caret is made by the markup's macros, no text of its
    // own: its glyph is placed at the next call, the added part's
    // \DIFadd; a made glyph there is the deleted part's)
    const caret = (g: Glyph, at: number) => {
      if (!g.synth) return false;
      const t = dec.decode(bytes.subarray(at, at + (g.end - g.start)));
      return t === "\\DIFadd" || t === "\\DIFaddFL";
    };
    const out = new Map<number, DiffMark>();
    const grow = (b: [number, number, number, number] | undefined, x: number, y: number): [number, number, number, number] => (b ? [Math.min(b[0], x), Math.min(b[1], y - 8), Math.max(b[2], x + 5), Math.max(b[3], y + 3)] : [x, y - 8, x + 5, y + 3]);
    for (const g of gs) {
      // (its place in the flat marked-up text: the build's files are its split)
      const at = g.file === null ? null : diffFlatAt(d, c.file, g.file, g.start);
      if (at === null) continue;
      // (the changes are in the text's order: the first whose markup ends past the glyph)
      let lo = 0, hi = d.changes.length;
      while (lo < hi) {
        const m = (lo + hi) >> 1;
        if (d.changes[m].out[1] <= at) lo = m + 1;
        else hi = m;
      }
      const x = d.changes[lo];
      if (!x || x.out[0] > at) continue;
      const m = out.get(lo) ?? { n: lo + 1, k, box: grow(undefined, g.x, g.y) };
      m.box = grow(m.box, g.x, g.y);
      if (dels[lo].some(([a, b]) => at >= a && at < b) || (dels[lo].length > 0 && caret(g, at))) m.del = grow(m.del, g.x, g.y);
      out.set(lo, m);
    }
    return [...out.values()];
  }

  async download(w: "pdf" | "tex"): Promise<void> {
    if (!this.c) return;
    const c = this.c;
    if (w === "tex") return this.h.save(c.d.tex, "application/x-tex", `${await this.base()} (changes).tex`);
    const pdf = await c.session.pdf();
    if (pdf?.length) this.h.save(pdf as BlobPart, "application/pdf", `${await this.base()} (changes).pdf`);
    else this.h.msg("No diff PDF yet. The marked-up document's build stopped. See ⓘ diagnostics for details.", false, true);
  }

  stop(): void {
    // (a start on its way ends where it is; the diff's pages no longer wanted, till a start shows them again)
    this.turn++;
    this.want = false;
    this.c?.transport.close();
    this.c = undefined;
    this.unopened = null;
    if (this.showing === "diff") {
      this.showing = "current";
      void this.h.session().resync();
    }
  }

  /** As Changes drives it: versions by the host's ids (`v` of one; null: the editor's text). */
  runner(v: (id: string) => V): ChangesRunner {
    return {
      start: (p, look, hide, say, count) => this.start(v(p.from), p.to === null ? null : v(p.to), look, hide, say, count),
      show: (on) => this.show(on),
      goto: (k) => this.goto(k),
      restyle: (l, hide) => this.restyle(l, hide),
      stop: () => this.stop(),
      download: (w) => void this.download(w),
      marks: (k) => this.marks(k),
      source: (n) => this.source(n),
    };
  }
}
