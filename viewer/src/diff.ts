// PhiTeX's latexdiff (phitex-diff, built as dist/diff.wasm: diff-wasm/):
// two versions' files in, the marked-up .tex (latexdiff's markup, flattened)
// and its changes out. Run in the core's host (corehost.ts: the offscreen
// document, an extension page where wasm is allowed; VS Code's extension
// host), for the compare (compare.ts). Offsets are UTF-8 bytes.

export interface DiffLoc {
  file: string;
  start: number;
  end: number;
}

export interface DiffChange {
  kind: "add" | "del" | "change";
  old: DiffLoc;
  new: DiffLoc;
  old_text: string;
  new_text: string;
  section: string | null;
  /** Its range in `tex`. */
  out: [number, number];
}

/** latexdiff's --type: how a change is marked. */
export type DiffMarkup = "underline" | "ctraditional" | "traditional" | "cfont" | "fontstrike" | "bold" | "changebar" | "culinechbar" | "invisible";
/** latexdiff's --subtype: what else marks it. */
export type DiffSubtype = "safe" | "color" | "marker";

/** How the diff looks: latexdiff's type and subtype, and the colors (an xcolor name or #RRGGBB). */
export interface DiffStyle {
  markup?: DiffMarkup;
  subtype?: DiffSubtype;
  add_color?: string;
  del_color?: string;
}

export interface DiffReq extends DiffStyle {
  old: Record<string, string>;
  new: Record<string, string>;
  main: string;
}

/**
 * The diff: the marked-up text, its changes, and the map back to the
 * user's files (phitex-diff's DiffOut): `map`'s runs `[out, len, file,
 * src]` are `len` bytes of `tex` at `out` that are those at `src` in
 * `files[file]`, in order.
 */
export interface DiffOut {
  tex: string;
  changes: DiffChange[];
  files?: string[];
  map?: [number, number, number, number][];
  /**
   * `tex` as the new version's files (phitex-diff's Split): `texts[k]`
   * file `files[k]`'s marked-up text, its `\input` commands kept, and
   * `runs[k]` its runs `[at, len, out]` that are `tex`'s (`len` bytes at
   * `at` of that text are those at `out` of `tex`), in order; none where
   * it can't be split.
   */
  split?: { texts: string[]; runs: [number, number, number][][] } | null;
  /** The new main file's text with the markup's definitions alone (phitex-diff's with_definitions). */
  prime?: string | null;
}

export type DiffReply = DiffOut | { error: string };

/**
 * Where byte `out` of the marked-up text is in the user's files, as
 * phitex-diff's DiffOut::source: in a run copied as it is, its very place;
 * in a change's markup, the change's place in the new version; in
 * latexdiff's own markup, the end of the run before it.
 */
export function diffSource(d: DiffOut, out: number): { file: string; at: number } | null {
  const map = d.map ?? [], files = d.files ?? [];
  let lo = 0, hi = map.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (map[mid][0] <= out) lo = mid + 1;
    else hi = mid;
  }
  const r = map[lo - 1];
  if (r && out < r[0] + r[1] && files[r[2]] !== undefined) return { file: files[r[2]], at: r[3] + (out - r[0]) };
  const c = d.changes.find((c) => out >= c.out[0] && out < c.out[1]);
  if (c) return { file: c.new.file, at: c.new.start };
  return r && files[r[2]] !== undefined ? { file: files[r[2]], at: r[3] + r[1] } : null;
}

/**
 * Where byte `at` of the user's `file` is in the marked-up text (the
 * editor's cursor followed on the diff's pages): in a run copied as it is,
 * its place; else in a change there, the change's markup; else the end of
 * the run before it in that file.
 */
export function diffPlace(d: DiffOut, file: string, at: number): number | null {
  const map = d.map ?? [], files = d.files ?? [];
  let before: number | null = null, best = -1;
  for (const [out, len, f, src] of map) {
    if (files[f] !== file) continue;
    if (at >= src && at < src + len) return out + (at - src);
    if (src + len <= at && src > best) [best, before] = [src, out + len];
  }
  const c = d.changes.find((c) => c.new.file === file && at >= c.new.start && at <= c.new.end);
  return c ? c.out[0] : before;
}

/** The texts a build of the marked-up document reads (its files by name): split into the new version's files where it could be, else the flat text as the main file `main`. */
export function diffTexts(d: DiffOut, main: string): Record<string, string> {
  const s = d.split, files = d.files ?? [];
  if (!s || !s.texts.length || s.texts.length !== files.length) return { [main]: d.tex };
  return Object.fromEntries(files.map((f, k) => [k === 0 ? main : f, s.texts[k]]));
}

/**
 * Where byte `at` of file `file` of the marked-up document's build is in
 * the flat marked-up text (phitex-diff's Split::flat_of): null where it is
 * not there (an `\input` command, a markup command closed or opened again
 * at a cut between files) or the file is none of the diff's. Not split,
 * the main file's text is the flat text.
 */
export function diffFlatAt(d: DiffOut, main: string, file: string, at: number): number | null {
  const f = file.replace(/^\.\//, "");
  if (!d.split || !d.split.texts.length) return f === main ? at : null;
  const files = d.files ?? [];
  const k = f === main ? 0 : files.indexOf(f) > 0 ? files.indexOf(f) : files.indexOf(`${f}.tex`);
  const runs = k >= 0 ? d.split.runs[k] : undefined;
  if (!runs) return null;
  let lo = 0, hi = runs.length;
  while (lo < hi) {
    const m = (lo + hi) >> 1;
    if (runs[m][0] + runs[m][1] <= at) lo = m + 1;
    else hi = m;
  }
  const r = runs[lo];
  return r && r[0] <= at ? r[2] + (at - r[0]) : null;
}

/**
 * Where byte `out` of the flat marked-up text is in the build's files
 * (diffFlatAt's inverse): the file (`main` for the first) and the byte
 * there; between two runs, the start of the next.
 */
export function diffSplitAt(d: DiffOut, main: string, out: number): { file: string; at: number } | null {
  if (!d.split || !d.split.texts.length) return { file: main, at: out };
  const files = d.files ?? [];
  let next: { file: string; at: number; out: number } | null = null;
  for (const [k, runs] of d.split.runs.entries()) {
    const file = k === 0 ? main : files[k];
    if (file === undefined) continue;
    for (const [a, len, o] of runs) {
      if (out >= o && out < o + len) return { file, at: a + (out - o) };
      if (o >= out && (!next || o < next.out)) next = { file, at: a, out: o };
    }
  }
  return next && { file: next.file, at: next.at };
}

interface Exports {
  memory: WebAssembly.Memory;
  ph_alloc(n: number): number;
  ph_diff(p: number, n: number): number;
  ph_out(): number;
}

/** The diff, from diff.wasm's bytes: one call at a time (its reply buffer is reused). */
export async function loadDiff(wasm: BufferSource): Promise<(r: DiffReq) => DiffReply> {
  const { instance } = await WebAssembly.instantiate(wasm, {});
  const x = instance.exports as unknown as Exports;
  return (r) => {
    const req = new TextEncoder().encode(JSON.stringify(r));
    const p = x.ph_alloc(req.length);
    new Uint8Array(x.memory.buffer, p >>> 0, req.length).set(req);
    const n = x.ph_diff(p, req.length);
    return JSON.parse(new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.ph_out() >>> 0, n))) as DiffReply;
  };
}
