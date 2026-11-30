// The diff's map (phitex-diff's DiffOut.map): a place on the diff's pages
// back to the user's files, and the editor's cursor onto the diff.
import { test } from "node:test";
import assert from "node:assert/strict";
import { diffFlatAt, diffPlace, diffSource, diffSplitAt, diffTexts, type DiffOut } from "../src/diff.ts";

// (new main.tex "Hello brave world.\n" and ch.tex "Chapter text.\n"; the
// diff's text "<head>Hello \DIFadd{brave }world.\n" then ch.tex's text)
const head = "\\begin{document}\n";
const tex = head + "Hello \\DIFadd{brave }world.\n" + "Chapter text.\n";
const at = (s: string) => tex.indexOf(s);
const d: DiffOut = {
  tex,
  files: ["main.tex", "ch.tex"],
  map: [
    [at("Hello"), 6, 0, 0],
    [at("world"), 7, 0, 12],
    [at("Chapter"), 14, 1, 0],
  ],
  changes: [
    {
      kind: "add",
      old: { file: "main.tex", start: 6, end: 6 },
      new: { file: "main.tex", start: 6, end: 11 },
      old_text: "",
      new_text: "brave",
      section: null,
      out: [at("\\DIFadd"), at("world")],
    },
  ],
};

test("a place on the diff's pages is its place in the user's files", () => {
  assert.deepEqual(diffSource(d, at("world") + 2), { file: "main.tex", at: 14 });
  assert.deepEqual(diffSource(d, at("text")), { file: "ch.tex", at: 8 });
  // (added text: the change's place)
  assert.deepEqual(diffSource(d, at("brave")), { file: "main.tex", at: 6 });
  // (before any run: the head, latexdiff's)
  assert.equal(diffSource(d, 0), null);
});

test("the editor's cursor is placed on the diff", () => {
  assert.equal(diffPlace(d, "main.tex", 14), at("world") + 2);
  assert.equal(diffPlace(d, "ch.tex", 8), at("text"));
  // (in the added word: its change's markup)
  assert.equal(diffPlace(d, "main.tex", 8), at("\\DIFadd"));
  assert.equal(diffPlace(d, "other.tex", 0), null);
});

// (the same diff split back into its files, as a build of it reads them:
// main.tex "<head>Hello \DIFadd{brave }world.\n\input{ch}\n", ch.tex
// "Chapter text.\n"; each file's runs that are the flat text's)
const mainSplit = head + "Hello \\DIFadd{brave }world.\n\\input{ch}\n";
const split: DiffOut = {
  ...d,
  split: {
    texts: [mainSplit, "Chapter text.\n"],
    runs: [[[0, at("Chapter"), 0]], [[0, 14, at("Chapter")]]],
  },
};

test("the texts a build of the diff reads: each file's marked-up text, else the flat text as the main file", () => {
  assert.deepEqual(diffTexts(split, "main.tex"), { "main.tex": mainSplit, "ch.tex": "Chapter text.\n" });
  assert.deepEqual(diffTexts(d, "main.tex"), { "main.tex": tex });
});

test("a place of a file the build read is its place in the flat text, and back", () => {
  // (in the main file, before its \input; in ch.tex, at its own offsets)
  assert.equal(diffFlatAt(split, "main.tex", "main.tex", head.length + 2), head.length + 2);
  assert.equal(diffFlatAt(split, "main.tex", "ch.tex", 8), at("text"));
  assert.equal(diffFlatAt(split, "main.tex", "./ch.tex", 8), at("text"));
  // (the \input command: no place in the flat text)
  assert.equal(diffFlatAt(split, "main.tex", "main.tex", mainSplit.indexOf("\\input") + 1), null);
  // (a file the diff did not read)
  assert.equal(diffFlatAt(split, "main.tex", "refs.bib", 0), null);
  assert.deepEqual(diffSplitAt(split, "main.tex", at("text")), { file: "ch.tex", at: 8 });
  assert.deepEqual(diffSplitAt(split, "main.tex", at("world")), { file: "main.tex", at: at("world") });
  // (not split: the main file is the flat text)
  assert.equal(diffFlatAt(d, "main.tex", "main.tex", 5), 5);
  assert.deepEqual(diffSplitAt(d, "main.tex", 5), { file: "main.tex", at: 5 });
});
