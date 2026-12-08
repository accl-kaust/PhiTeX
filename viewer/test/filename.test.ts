// A downloaded PDF's name (filename.ts): the PDF's title made a file name
// every system takes, else the host's name for the document, never empty;
// the same rule as phitex watch's (crates/editor/live/src/filename.rs,
// whose tests have these cases).
//
//   scripts/viewer-test.sh

import { test } from "node:test";
import assert from "node:assert/strict";
import { cleanName, fileStem, jobOf } from "../src/filename.ts";

test("a title with Unicode is kept as it is", () => {
  assert.equal(fileStem("Über die Primzahlen — ζ(s)", "thesis"), "Über die Primzahlen — ζ(s)");
  assert.equal(fileStem("量子 計算", "x"), "量子 計算");
  // (a UTF-16 title as the core decodes it: astral characters whole)
  assert.equal(fileStem("A\u{1F600} b", "x"), "A\u{1F600} b");
});

test("the characters a system refuses go, white space is one space, no dots or spaces at the ends", () => {
  assert.equal(fileStem('A/B\\C: *what?* "x" <y> |z|', "t"), "A B C what x y z");
  assert.equal(fileStem("  tab\there\nnew\u0000line\u007f  ", "t"), "tab here new line");
  assert.equal(fileStem("...hidden.", "t"), "hidden");
  assert.equal(fileStem("con", "t"), "con_");
});

test("no title: the host's name, else document", () => {
  assert.equal(fileStem(null, "thesis"), "thesis");
  assert.equal(fileStem(undefined, "thesis"), "thesis");
  assert.equal(fileStem("", "thesis"), "thesis");
  assert.equal(fileStem(" ?*/ ", "thesis"), "thesis");
  assert.equal(fileStem(null, ""), "document");
  assert.equal(fileStem("::", "//"), "document");
  assert.equal(jobOf("chapters/thesis.tex"), "thesis");
  assert.equal(jobOf("C:\\paper\\Main.TEX"), "Main");
  assert.equal(jobOf(null), "");
});

test("a very long title is cut: at a space near the bound, at 120 characters, at 200 UTF-8 bytes", () => {
  const s = fileStem("word ".repeat(60), "t");
  assert.ok([...s].length <= 120 && s.endsWith("word") && !s.endsWith(" "), s);
  assert.equal([...fileStem("x".repeat(500), "t")].length, 120);
  const cjk = fileStem("漢".repeat(500), "t");
  assert.equal([...cjk].length, 66);
  assert.ok(new TextEncoder().encode(cjk).length <= 200);
  // (an astral character is never cut in half)
  const emoji = cleanName("\u{1F600}".repeat(100));
  assert.equal(emoji, "\u{1F600}".repeat(50));
});
