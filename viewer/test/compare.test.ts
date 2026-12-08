// The Diff's problems at the user's own lines (compare.ts's diffDiagnostics):
// a place of the marked-up text taken through the diff's map.
import { test } from "node:test";
import assert from "node:assert/strict";
import { diffDiagnostics } from "../src/compare.ts";
import type { DiffOut } from "../src/diff.ts";
import type { Diagnostic } from "../src/diagnostics.ts";

// (the user's main.tex, and the marked-up text: a head of markup, then the
// user's lines, the second with an added word)
const user = "\\documentclass{article}\n\\begin{document}\nOne \\foo here.\nTwo more.\n\\end{document}\n";
const head = "\\documentclass{article}\n%DIF PREAMBLE\n\\def\\DIFadd#1{#1}\n%DIF END\n\\begin{document}\n";
const tex = head + "One \\foo here.\nTwo \\DIFadd{more}.\n\\end{document}\n";
const b = (s: string, t = tex) => new TextEncoder().encode(t.slice(0, t.indexOf(s))).length;
const d: DiffOut = {
  tex,
  files: ["main.tex"],
  map: [
    [0, b("%DIF PREAMBLE"), 0, 0],
    [b("\\begin{document}"), b("Two ") - b("\\begin{document}"), 0, b("\\begin{document}", user)],
  ],
  changes: [],
};
const texts = (f: string) => (f === "main.tex" ? user : undefined);
const at = (line: number, col: number, range?: [number, number]): Diagnostic => ({
  severity: "error",
  code: "tex",
  message: "Undefined control sequence",
  file: "main.tex",
  line,
  problem: { severity: "error", code: "tex", message: "Undefined control sequence", notes: [], help: [], suggestions: [], file: "main.tex", line, col, range, excerpt: { text: "", start: col - 1, len: 4 }, context: [], included: [], box: null },
});

test("a problem of the marked-up text is at the user's line, its excerpt that line", () => {
  const line = tex.slice(0, tex.indexOf("One")).split("\n").length;
  const [x] = diffDiagnostics([at(line, 5, [b("\\foo"), b("\\foo") + 4])], d, "main.tex", texts);
  assert.equal(x.file, "main.tex");
  assert.equal(x.line, 3);
  assert.deepEqual(x.problem?.excerpt, { text: "One \\foo here.", start: 4, len: 4 });
  // (by its line and column where the build gave no bytes)
  const [y] = diffDiagnostics([at(line, 5)], d, "main.tex", texts);
  assert.equal(y.line, 3);
  assert.equal(y.problem?.col, 5);
  // (an empty range, [0, 0], is no place: its line and column are)
  const [z] = diffDiagnostics([at(line, 5, [0, 0])], d, "main.tex", texts);
  assert.equal(z.line, 3);
});

test("a problem in the markup's own definitions has no line of the user's; another file's is as it was", () => {
  const map = { ...d, map: d.map!.slice(1) };
  const [x] = diffDiagnostics([at(3, 1)], map, "main.tex", texts);
  assert.equal(x.line, undefined);
  assert.equal(x.problem?.excerpt, null);
  const other = { ...at(2, 1), file: "refs.bib" };
  assert.deepEqual(diffDiagnostics([other], d, "main.tex", texts), [other]);
});

// (a compare stopped, or another asked, while its version is still being fetched)
import { Compare, type CompareHost } from "../src/compare.ts";
import type { PreviewSession } from "../src/session.ts";

/** A compare whose versions come when the test says, counting its sessions made (connect). */
function racing() {
  const waiting: ((f: Record<string, string>) => void)[] = [];
  const made = { connects: 0, diffs: 0 };
  const editor = { main: "main.tex", texts: () => ({ "main.tex": user }), resync: async () => {} } as unknown as PreviewSession;
  const h: CompareHost<number> = {
    session: () => editor,
    core: { request: async () => (made.diffs++, { ok: true, json: { ...d, changes: [] } }) } as unknown as CompareHost<number>["core"],
    onChanges: () => {},
    files: () => new Promise((ok) => waiting.push(ok)),
    connect: async () => (made.connects++, { request: async () => ({ ok: false }), close: () => {} }) as never,
    sink: () => ({}) as never,
    goto: () => {},
    save: () => {},
    msg: () => {},
    options: {},
  };
  return { c: new Compare<number>(h), waiting, made, editor };
}
const settle = () => new Promise((ok) => setTimeout(ok, 0));

test("a compare stopped while its version is fetched makes nothing when it comes: the editor's pages stay shown", async () => {
  const { c, waiting, made, editor } = racing();
  c.show(true);
  const got = c.start(1, null, { colors: "blue", ins: "wavy", del: "strike", fig: "side" }, false, () => {}, () => {});
  await settle();
  c.stop();
  waiting[0]({ "main.tex": user });
  assert.deepEqual(await got, []);
  assert.equal(made.diffs, 0);
  assert.equal(made.connects, 0);
  assert.equal(c.showing, "current");
  assert.equal(c.shown(), editor);
  // (no diff wanted after a stop: the editor's pages gated on)
  assert.equal(c.editorShown(), true);
});

test("a compare another start took over makes no session of its own when its version comes", async () => {
  const { c, waiting, made } = racing();
  c.show(true);
  const look = { colors: "blue", ins: "wavy", del: "strike", fig: "side" } as const;
  const first = c.start(1, null, look, false, () => {}, () => {});
  await settle();
  void c.start(2, null, look, false, () => {}, () => {});
  await settle();
  waiting[0]({ "main.tex": user });
  assert.deepEqual(await first, []);
  assert.equal(made.diffs, 0);
  assert.equal(made.connects, 0);
});

test("a problem in a file the diff split out is at its user's line, through the flat text", () => {
  // (the user's main.tex and ch.tex; the flat marked-up text, main.tex's then ch.tex's; the build read
  // the marked-up main.tex (its \input kept) and ch.tex, the latter as the user's)
  const ch = "Intro.\nA \\bar there.\n";
  const user2 = "\\documentclass{article}\n\\begin{document}\n\\input{ch}\n\\end{document}\n";
  const flat = head + ch + "\\end{document}\n";
  const marked = head + "\\input{ch}\n\\end{document}\n";
  const f = (s: string) => new TextEncoder().encode(flat.slice(0, flat.indexOf(s))).length;
  const dd: DiffOut = {
    tex: flat,
    files: ["main.tex", "ch.tex"],
    map: [
      [0, b("%DIF PREAMBLE"), 0, 0],
      [f("Intro"), ch.length, 1, 0],
    ],
    changes: [],
    split: { texts: [marked, ch], runs: [[[0, head.length, 0], [head.length + "\\input{ch}\n".length, "\\end{document}\n".length, f("\\end{document}")]], [[0, ch.length, f("Intro")]]] },
  };
  const texts2 = (x: string) => (x === "main.tex" ? user2 : x === "ch.tex" ? ch : undefined);
  const [x] = diffDiagnostics([{ ...at(2, 3, [9, 13]), file: "ch.tex" }], dd, "main.tex", texts2, { "main.tex": marked, "ch.tex": ch });
  assert.equal(x.file, "ch.tex");
  assert.equal(x.line, 2);
  assert.deepEqual(x.problem?.excerpt, { text: "A \\bar there.", start: 2, len: 4 });
  // (by its line and column)
  const [y] = diffDiagnostics([{ ...at(2, 3), file: "ch.tex" }], dd, "main.tex", texts2, { "main.tex": marked, "ch.tex": ch });
  assert.equal(y.line, 2);
  assert.equal(y.problem?.col, 3);
});
