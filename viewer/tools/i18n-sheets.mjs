// The translators' review sheets (docs/i18n/review-<lang>.csv): one row a
// key, its English, the draft, where it appears (the file and line that say
// it, and what it is there: a button, a tooltip, a setting's help…), the
// screenshot that shows it, and two empty columns for the reviewer. The
// glossary (docs/i18n/glossary-<lang>.md) is the reviewer's first page.
//
//   node viewer/tools/i18n-sheets.mjs [FRONTENDS]   # FRONTENDS: a phitex-frontends checkout (its keys' places)
import fs from "node:fs";
import path from "node:path";
import { LANGS, LANG_NAMES, table } from "../src/i18n/index.ts";

const repo = path.resolve(import.meta.dirname, "../..");
const frontends = process.argv[2] ? path.resolve(process.argv[2]) : null;
const out = path.join(repo, "docs/i18n");

const walk = (d, acc = []) => {
  if (!fs.existsSync(d)) return acc;
  for (const f of fs.readdirSync(d, { withFileTypes: true })) {
    const p = path.join(d, f.name);
    if (f.isDirectory()) {
      if (!["node_modules", "i18n", "common", "phitex"].includes(f.name)) walk(p, acc);
    } else if (/\.(ts|html|json)$/.test(f.name)) acc.push(p);
  }
  return acc;
};
const sources = [
  ...walk(path.join(repo, "viewer/src")).map((f) => [f, path.relative(repo, f)]),
  ...["crates/cli/viewer/cli.ts", "crates/cli/viewer/dir.ts"].map((f) => [path.join(repo, f), f]),
  ...(frontends ? [...walk(path.join(frontends, "apps/overleaf")), ...walk(path.join(frontends, "apps/vscode/src")), path.join(frontends, "apps/vscode/package.json"), ...walk(path.join(frontends, "common/src"))].map((f) => [f, `frontends/${path.relative(frontends, f)}`]) : []),
].filter(([f]) => fs.existsSync(f) && !f.includes("/node_modules/") && !f.includes("/_locales/") && !/package\.nls/.test(f));
const texts = sources.map(([f, rel]) => [rel, fs.readFileSync(f, "utf8").split("\n")]);

/** Where each part of the interface is, in words. */
const AREAS = {
  panel: "the preview panel (all hosts)",
  changes: "± Changes popover (Diff, Blame)",
  review: "notes and review of an agent's edits (phitex watch)",
  watch: "the phitex watch page",
  dirpage: "phitex watch's folder page",
  blame: "Blame",
  commits: "the version list in ± Changes",
  files: "phitex watch's file list",
  folders: "phitex watch's folder list",
  viewer: "the pages (link previews, Back, citations)",
  diagnostics: "the problems list (PhiTeX's own checks)",
  problems: "the problems list",
  session: "messages about the engine",
  keys: "keyboard shortcuts dialog",
  hints: "\"Did you know?\" hints under the loading animation",
  openings: "loading animations",
  outline: "the contents panel",
  compare: "± Changes' Diff",
  sheetline: "the loading step's line",
  ctxmenu: "context menu",
  wasp: "Colour lines' presets",
  words: "messages about the engine",
  overleaf: "Overleaf: the toolbar, tips, tour, ⚡ Instant settings",
  olfolders: "Overleaf's project dashboard: folders and statuses",
  olblame: "Overleaf's history in ± Changes",
  olhistory: "Overleaf's history in ± Changes",
  popup: "the extension's toolbar popup",
  news: "What's new (release notes)",
  terms: "the extension's terms",
  dom: "Overleaf dialogs",
  report: "Report a problem",
  mirror: "messages between Overleaf tabs",
  engine: "messages about the engine",
  diffui: "the ± Changes button in Overleaf",
  vscode: "VS Code: notifications, status bar, preview, quick picks",
  vscodepkg: "VS Code: command palette titles and the Settings editor",
  entries: "messages about unreadable files",
  manifest: "the browser stores' listing and the toolbar button",
  i18n: "Language setting",
};
/** What a place says it is, from the line that uses the key. */
function what(line) {
  if (/title=|\.title\s*=|title:/.test(line)) return "tooltip";
  if (/aria-label/.test(line)) return "screen-reader label";
  if (/placeholder/.test(line)) return "placeholder";
  if (/label:/.test(line)) return "name";
  if (/help:/.test(line)) return "explanation";
  if (/\bmsg\(|toast\(|show\w*Message|confirm\(/.test(line)) return "message";
  if (/button/.test(line)) return "button";
  if (/data-i18n/.test(line)) return "text";
  return "";
}
/** The screenshot that shows a key's area (docs/i18n/screenshots.md lists them all). */
function shot(key, l) {
  const ns = key.split(".")[0];
  const L = l;
  if (/^panel\.group_|^panel\.language|setting|_help$/.test(key)) return `overleaf-${L}-06-settings.png, watch-${L}-4-settings.png`;
  return (
    {
      changes: `overleaf-${L}-04-changes.png, overleaf-${L}-05-changes-pick.png`,
      commits: `overleaf-${L}-05-changes-pick.png`,
      problems: `overleaf-${L}-03-problems.png, watch-${L}-2-problems.png`,
      diagnostics: `overleaf-${L}-03-problems.png`,
      news: `overleaf-${L}-01-whats-new.png`,
      olfolders: `overleaf-${L}-08-dashboard.png`,
      overleaf: `overleaf-${L}-02-toolbar.png`,
      watch: `watch-${L}-1-pages.png`,
      panel: `watch-${L}-1-pages.png, watch-${L}-3-menu.png`,
      vscode: `vscode-${L}-preview.png`,
      outline: `watch-${L}-1-pages.png`,
    }[ns] ?? ""
  );
}
const csv = (cells) => cells.map((c) => (/[",\n]/.test(c) ? `"${c.replace(/"/g, '""')}"` : c)).join(",");

const en = table("en");
const places = new Map();
for (const k of Object.keys(en)) {
  const hits = [];
  for (const [rel, lines] of texts)
    lines.forEach((ln, i) => {
      if (ln.includes(`"${k}"`) || ln.includes(`%${k}%`) || (k.startsWith("manifest.") && rel.endsWith("manifest.base.json") && ln.includes(`__MSG_${k.slice(9)}__`))) hits.push(`${rel}:${i + 1}${what(ln) ? ` (${what(ln)})` : ""}`);
    });
  places.set(k, `${AREAS[k.split(".")[0]] ?? ""}${hits.length ? ` — ${hits.slice(0, 3).join("; ")}${hits.length > 3 ? "; …" : ""}` : ""}`);
}

/** The extension's release notes (the frontends' news.ts), newest first; none without FRONTENDS. */
const news = frontends ? (await import(path.join(frontends, "apps/overleaf/src/news.ts"))).NEWS : [];

fs.mkdirSync(out, { recursive: true });
for (const l of LANGS.filter((x) => x !== "en")) {
  const t = table(l);
  const rows = [csv(["key", "English", `${LANG_NAMES[l]} (draft)`, "where it appears", "screenshot", "your correction", "note"])];
  for (const k of Object.keys(en)) rows.push(csv([k, en[k], t[k], places.get(k) ?? "", shot(k, l), "", ""]));
  // (the extension's release notes carry their own languages: one row a title or item, keyed news:VERSION:title or news:VERSION:N; an empty draft shows the English till it is written)
  for (const n of news) {
    const notes = [["title", n.title], ...n.items.map((x, i) => [String(i + 1), x])];
    for (const [part, x] of notes) {
      const e = typeof x === "string" ? x : x.en;
      const d = typeof x === "string" ? "" : (x[l] ?? "");
      rows.push(csv([`news:${n.version}:${part}`, e, d, `${AREAS.news} — frontends/apps/overleaf/src/news.ts (${n.version})`, part === "title" || n === news[0] ? `overleaf-${l}-01-whats-new.png` : "", "", ""]));
    }
  }
  fs.writeFileSync(path.join(out, `review-${l}.csv`), `﻿${rows.join("\r\n")}\r\n`);
  console.log(`docs/i18n/review-${l}.csv: ${rows.length - 1} rows`);
}
