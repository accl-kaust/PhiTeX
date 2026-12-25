// The interface's string tables (viewer/src/i18n): every language has
// every key of English and no other, each message the same placeholders,
// plural and select arguments and inline tags as English's, every plural a
// branch "other"; every key of the viewer's is used by its sources; the
// messages format; and no English literal is left where a person reads it
// (viewer/tools/i18n-lint.mjs, its allowlist i18n-allow.json).

import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { ARABIC_DIGITS, LANGS, autoLang, chooseLang, format, locale, pick, setLang, table, tr, trIn, type Key } from "../src/i18n/index.ts";
import { lint } from "../tools/i18n-lint.mjs";

const here = path.dirname(new URL(import.meta.url).pathname);
const repo = path.resolve(here, "../..");
const en = table("en");
const keys = Object.keys(en) as Key[];

/** A message's arguments, `name` or `name:plural`/`name:select`, read as format() reads them (an option's body is a message of its own; a `{word}` there with no comma is a placeholder too, so a select's bodies are skipped by their selectors). */
function parse(msg: string, out = new Set<string>()): Set<string> {
  let i = 0;
  while (i < msg.length) {
    if (msg[i] !== "{") {
      i++;
      continue;
    }
    const m = /^\{([A-Za-z_]\w*)(\}|,\s*(plural|select)\s*,)/.exec(msg.slice(i));
    if (!m) {
      i++;
      continue;
    }
    if (m[2] === "}") {
      out.add(m[1]);
      i += m[0].length;
      continue;
    }
    out.add(`${m[1]}:${m[3]}`);
    let j = i + m[0].length;
    for (;;) {
      while (j < msg.length && /\s/.test(msg[j])) j++;
      if (j >= msg.length || msg[j] === "}") break;
      const sel = /^(=\d+|[\w-]+)\s*\{/.exec(msg.slice(j));
      if (!sel) break;
      j += sel[0].length;
      let depth = 1;
      const from = j;
      while (j < msg.length && depth) (msg[j] === "{" ? depth++ : msg[j] === "}" ? depth-- : 0), j++;
      parse(msg.slice(from, j - 1), out);
    }
    i = j + 1;
  }
  return out;
}
/** Its placeholders (each argument's name). */
function args(msg: string): string[] {
  return [...new Set([...parse(msg)].map((a) => a.split(":")[0]))].sort();
}
/** Its plural and select arguments, with their kinds. */
function choices(msg: string): string[] {
  return [...parse(msg)].filter((a) => a.includes(":")).sort();
}
/** Its inline tags, counted. */
function tags(msg: string): string[] {
  return [...msg.matchAll(/<\/?(b|code|i|kbd)>/g)].map((m) => m[0]).sort();
}

test("every language has exactly English's keys", () => {
  for (const l of LANGS) {
    const t = table(l);
    assert.deepEqual(Object.keys(t).filter((k) => !(k in en)), [], `${l}: keys English has not`);
    assert.deepEqual(keys.filter((k) => !(k in t)), [], `${l}: keys missing`);
    for (const k of keys) assert.ok(typeof t[k] === "string" && t[k].trim() !== "", `${l}: ${k} is empty`);
  }
});

test("each message has English's placeholders, plurals, selects and tags", () => {
  const bad: string[] = [];
  for (const l of LANGS)
    for (const k of keys) {
      const a = en[k], b = table(l)[k];
      if (args(a).join() !== args(b).join()) bad.push(`${l} ${k}: placeholders ${args(b)} for ${args(a)}`);
      if (choices(a).join() !== choices(b).join()) bad.push(`${l} ${k}: plural/select ${choices(b)} for ${choices(a)}`);
      if (tags(a).join() !== tags(b).join()) bad.push(`${l} ${k}: tags ${tags(b)} for ${tags(a)}`);
    }
  assert.deepEqual(bad, []);
});

test("every plural and select has an other branch, and every message formats", () => {
  const bad: string[] = [];
  for (const l of LANGS)
    for (const k of keys) {
      const msg = table(l)[k];
      for (const m of msg.matchAll(/\{\s*\w+\s*,\s*(plural|select)\s*,/g)) {
        // (the options after it, to its closing brace)
        let i = m.index! + m[0].length, depth = 1;
        const from = i;
        while (i < msg.length && depth) (msg[i] === "{" ? depth++ : msg[i] === "}" ? depth-- : 0), i++;
        if (!/(^|\s|\})other\s*\{/.test(msg.slice(from, i))) bad.push(`${l} ${k}: a ${m[1]} with no other`);
      }
      const params = Object.fromEntries(args(en[k]).map((a) => [a, choices(en[k]).includes(`${a}:plural`) ? 3 : "x"]));
      for (const n of [0, 1, 2, 3, 5, 11, 100]) {
        const out = format(msg, Object.fromEntries(Object.entries(params).map(([a, v]) => [a, typeof v === "number" ? n : v])), l);
        for (const a of Object.keys(params)) if (new RegExp(`\\{\\s*${a}\\s*[},]`).test(out)) bad.push(`${l} ${k}: {${a}} left unfilled`);
      }
    }
  assert.deepEqual([...new Set(bad)], []);
});

test("plurals take each language's forms; numbers its digits", () => {
  assert.equal(trIn("en", "panel.n_errors", { n: 1 }), "1 error");
  assert.equal(trIn("en", "panel.n_errors", { n: 4 }), "4 errors");
  assert.equal(format("{n, plural, zero {z} one {o} two {t} few {f} many {m} other {x}}", { n: 0 }, "ar"), "z");
  assert.equal(format("{n, plural, zero {z} one {o} two {t} few {f} many {m} other {x}}", { n: 2 }, "ar"), "t");
  assert.equal(format("{n, plural, zero {z} one {o} two {t} few {f} many {m} other {x}}", { n: 5 }, "ar"), "f");
  assert.equal(format("{n, plural, zero {z} one {o} two {t} few {f} many {m} other {x}}", { n: 11 }, "ar"), "m");
  assert.equal(format("{n, plural, =0 {none} one {# page} other {# pages}}", { n: 0 }, "en"), "none");
  assert.equal(format("{n} pages", { n: 1234 }, "ar"), "1234 pages");
  assert.equal(format("{w, select, version {a version} other {a commit}}", { w: "version" }, "en"), "a version");
  // (a brace that names no parameter is text: TeX's)
  assert.equal(format("Add \\usepackage{xcolor} to {file}", { file: "main.tex" }, "en"), "Add \\usepackage{xcolor} to main.tex");
});

test("a language is chosen from a setting or a host's languages, else English", () => {
  assert.equal(pick(["es-MX"]), "es");
  assert.equal(pick(["zh-Hans-CN"]), "zh-CN");
  assert.equal(pick(["zh"]), "zh-CN");
  assert.equal(pick(["zh-TW", "fr"]), "en");
  assert.equal(pick(["fr", "ar-EG"]), "ar");
  assert.equal(pick(["hi_IN"]), "hi");
  assert.equal(setLang("auto", ["de", "es"]), "es");
  assert.equal(setLang("ar", ["es"]), "ar");
  assert.equal(setLang("en", ["es"]), "en");
  assert.equal(tr("panel.rebuild"), "Rebuild");
});

test("Automatic on Overleaf: its language when it is one of ours but English, else the browser's", () => {
  // (Overleaf has no Arabic or Hindi interface: its English says nothing of the person's)
  assert.equal(autoLang("en", ["ar-SA", "en"]), "ar");
  assert.equal(autoLang("en-GB", ["hi-IN"]), "hi");
  assert.equal(autoLang("es", ["ar"]), "es");
  assert.equal(autoLang("zh-CN", ["hi"]), "zh-CN");
  assert.equal(autoLang("fr", ["hi", "fr"]), "hi");
  assert.equal(autoLang("en", ["fr", "de"]), "en");
  assert.equal(autoLang(null, ["es-AR"]), "es");
  assert.equal(chooseLang("auto", "en", ["ar"]), "ar");
  assert.equal(chooseLang(undefined, "en", ["ar"]), "ar");
  assert.equal(chooseLang("en", "es", ["ar"]), "en");
  assert.equal(chooseLang("hi", "en", []), "hi");
});

test("Arabic's digits are one switch, Latin by default", () => {
  assert.equal(ARABIC_DIGITS, "latn");
  assert.equal(locale("ar"), `ar-u-nu-${ARABIC_DIGITS}`);
  assert.equal(new Intl.NumberFormat(locale("ar")).format(1234), "1,234");
});

/** The viewer's sources: what uses the viewer's keys. */
const sources = [
  ...fs.readdirSync(path.join(repo, "viewer/src")).filter((f) => f.endsWith(".ts")).map((f) => path.join(repo, "viewer/src", f)),
  ...fs.readdirSync(path.join(repo, "viewer/src/openings")).filter((f) => f.endsWith(".ts")).map((f) => path.join(repo, "viewer/src/openings", f)),
  path.join(repo, "crates/cli/viewer/cli.ts"),
  path.join(repo, "crates/cli/viewer/dir.ts"),
];

/** Namespaces only the extensions use (the frontends' own test checks them, with their sources). */
const FRONTENDS = /^(overleaf|olfolders|olblame|olhistory|popup|news|terms|dom|report|mirror|engine|diffui|vscode|vscodepkg|entries|manifest)\./;
/** Keys made at run time from a name: their prefixes. */
const DYNAMIC = /^changes\.kind_/;

test("every viewer key is used by the viewer's sources", () => {
  const text = sources.map((f) => fs.readFileSync(f, "utf8")).join("\n");
  const unused = keys.filter((k) => !FRONTENDS.test(k) && !DYNAMIC.test(k) && !text.includes(`"${k}"`));
  assert.deepEqual(unused, []);
});

test("no English literal is left where a person reads it", () => {
  const allow = JSON.parse(fs.readFileSync(path.join(here, "i18n-allow.json"), "utf8"));
  const files = sources.filter((f) => !/opening-art\.ts$|badapple-data\.ts$|\/i18n\//.test(f));
  const found = lint(files, allow).map((x: { file: string; line: number; text: string; why: string }) => `${path.relative(repo, x.file)}:${x.line} (${x.why}) ${x.text}`);
  assert.deepEqual(found, []);
});
