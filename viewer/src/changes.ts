// Changes: Compare and Blame as one, a popover anchored to the toolbar's
// ± Changes button (the panel's, or a host's own: Overleaf's toolbar). A
// click opens it; a second click, ✕, Esc or a press outside it closes it
// (a pointer passing does not; nor a press on the pages while Blame waits
// for one there, a line's card, nor a drag begun inside it). Closing it
// leaves a diff on the pages, to be read with nothing over them, the
// button pressed meanwhile: Stop comparing or Current ends that.
// Opening it starts nothing: a diff is typeset once a pair is chosen, Blame
// worked out once its half is clicked; the history is read when asked for.
//
// - Diff: From → To, two identical fields; the body the list of changes,
//   grouped by place, with kind filters; the footer Hide deletions, n of m,
//   ‹ › (and ] [). Clicking From or To opens the history picker
//   (commits.ts) in place of the list: quick choices, then the graph.
// - Blame (blame.ts): no range, the paper as it is now: colour by Author
//   or Age, who wrote this version (share bars: click picks out a person's
//   lines), the commits that still own lines (click picks out a commit's;
//   each with its Skip).
// - The look: the mode's few settings in a block at the top of its list,
//   always open (⚙ goes to it), its others and all of these in the panel's
//   Settings, Changes ("All settings…"), kept as the viewer's other ones.
//
// Reading the history is never a frozen panel: rows shaped like the real
// ones while the first page comes, a progress line ("Reading history… 340
// of ~1,200 edits") with a real bar where the total is known, the list and
// the graph filling in as pages arrive, and a failed read says what failed
// with Try again. Each host gives its history and its diff (ChangesHost);
// the view is the same everywhere.

import { Commits, COMMITS_CSS, initials, mergedVia, PressHold, type Commit } from "./commits.ts";
import { AGE_RAMPS, AUTHOR_COLORS, BLAME_LOOK, OVERLEAF_COLORS, UNCOMMITTED, agoWords, type Blame, type BlameCommit, type BlameLook } from "./blame.ts";
import type { DiffChange } from "./diff.ts";
import { html } from "./html.ts";
import { closeMenu, contextMenu, type MenuItem } from "./ctxmenu.ts";
import { locale, tr, type Key } from "./i18n/index.ts";
/** Two versions: `from` a commit (a version), `to` another, null the working tree (the editor's text). */
export interface Pair {
  from: string;
  to: string | null;
}

/** How the diff looks: colours, how added and deleted text are marked, a changed figure. */
export interface ChangesDiffLook {
  colors: "blue" | "green" | "safe" | "mono";
  ins: "wavy" | "line" | "mark" | "colour";
  del: "strike" | "mark" | "caret";
  fig: "side" | "over" | "new";
  /** Change bars in the margin (latexdiff's classic marks with them). */
  bars?: boolean;
}

/** The colour presets: added, deleted. */
export const DIFF_COLORS: Record<ChangesDiffLook["colors"], [string, string, string]> = {
  blue: ["#1347ae", "#bb1b1b", tr("changes.blue_red")],
  green: ["#1a7f37", "#cf222e", tr("changes.green_red")],
  safe: ["#0072B2", "#D55E00", tr("changes.blue_orange_colour_blind")],
  mono: ["#111111", "#7a7a7a", tr("changes.black_grey_print")],
};

export const DIFF_LOOK: ChangesDiffLook = { colors: "blue", ins: "wavy", del: "strike", fig: "side", bars: false };

/** What the popover keeps between visits (the viewer's settings). */
/** What ± Changes does, its button's title (the badge's meaning added when it shows a number). */
export const CHANGES_TITLE = tr("changes.changes_see_what_changed");

export interface ChangesPrefs {
  mode: "diff" | "blame";
  diff: ChangesDiffLook;
  blame: BlameLook;
  hide: boolean;
  kinds: string[];
}

/** A change as the list shows it: its kind and place, its text before and after, and who made it where the host can tell. */
export interface ChangeItem {
  /** Its index in the diff's changes (the runner's goto takes it, from 1). */
  k: number;
  kind: "Text" | "Section" | "Citation" | "Table" | "Figure" | "Equation" | "Bibliography";
  sec: string;
  old: string;
  neu: string;
  file: string;
  /** Where its new text is in its file, and its old text in the old one (UTF-8 bytes). */
  at?: number;
  end?: number;
  oldAt?: number;
  oldEnd?: number;
  who?: { name: string; color?: string; time?: number; short?: string; via?: string | null };
  /** Not committed (typed since the last commit or version). */
  wip?: boolean;
  /** Its deleted text's words, longer than `old` (the card for deleted text not shown). */
  was?: string;
}

export const KINDS: ChangeItem["kind"][] = ["Text", "Section", "Citation", "Table", "Figure", "Equation", "Bibliography"];

/** A kind of change in the person's words (KINDS are its names in the code). */
export function kindWord(k: ChangeItem["kind"]): string {
  return tr(`changes.kind_${k.toLowerCase()}` as Key);
}

/** A change's words as the page shows them: its source without commands, braces and math marks. */
export function words(src: string, n = 12): string {
  return src.replace(/%.*$/gm, " ").replace(/\\(?:cite[tp]?|ref|label|eqref|includegraphics)\*?(\[[^\]]*\])?\{[^}]*\}/g, (m) => (/\\cite/.test(m) ? `[${m.replace(/.*\{|\}/g, "")}]` : " ")).replace(/\\[a-zA-Z@]+\*?/g, " ").replace(/[{}$\\%&~^_#[\]]/g, " ").split(/\s+/).filter(Boolean).slice(0, n).join(" ");
}

/** A diff's change as the list shows it. */
export function itemOf(c: DiffChange, k: number): ChangeItem {
  const both = `${c.old_text}\n${c.new_text}`;
  const kind: ChangeItem["kind"] = /\\(sub)*section\*?\{|\\chapter\*?\{|\\paragraph\{/.test(both)
    ? "Section"
    : /\\includegraphics|\\begin\{figure|\\begin\{tikzpicture/.test(both)
      ? "Figure"
      : /\\begin\{(tabular|table)|&.*\\\\/.test(both)
        ? "Table"
        : /\\(bibliography|printbibliography)\b|\\begin\{thebibliography\}/.test(both)
          ? "Bibliography"
          : /\\(cite[a-z]*|bibitem)\b/.test(both) && words(c.new_text.replace(/\\cite[a-z]*\{[^}]*\}/g, "")) === words(c.old_text.replace(/\\cite[a-z]*\{[^}]*\}/g, ""))
            ? "Citation"
            : /\\begin\{(equation|align|gather|multline)|\$\$|\\\[/.test(both)
              ? "Equation"
              : "Text";
  const img = (t: string) => /\\includegraphics\*?(?:\[[^\]]*\])?\{([^}]*)\}/.exec(t)?.[1];
  let old = words(c.old_text), neu = words(c.new_text);
  if (kind === "Figure" && (img(c.old_text) || img(c.new_text))) (old = img(c.old_text) ?? old), (neu = img(c.new_text) ? `${img(c.new_text)}${img(c.old_text) ? " replaced" : ""}` : neu);
  if (kind === "Section") (old = old || ""), (neu = neu || "");
  return { k, kind, sec: c.section ?? c.new.file ?? c.old.file, old: c.kind === "add" ? "" : old, neu: c.kind === "del" ? "" : neu, file: c.new.file, at: c.new.start, end: c.new.end, oldAt: c.old.start, oldEnd: c.old.end, was: c.kind === "add" ? "" : words(c.old_text, 70) };
}

/** What Changes needs of its host: the history, the diff, and where the user was last. */
export interface ChangesHost {
  /** History rows, newest first: `skip`.., at most `limit` (git's `diff_log`; Overleaf's edit sessions); or why there are none. */
  log(skip: number, limit: number): Promise<Commit[] | string>;
  /** The host's word for a commit and whether it has hashes (Overleaf: "version", none). */
  words?: { commit?: string; hashes?: boolean };
  /** The working tree's row in the graph; null: none. */
  tree?: { title: string; detail: string } | null;
  /** The version the user had when they last opened the project, if known. */
  lastVisit?(): string | null;
  /** The diff between two versions, typeset (its marks on the pages). Absent: no Diff. */
  diff?: ChangesRunner;
  /** Each change's author and time, where the host can tell, filled in as they are known (`done` once all are). */
  attribute?(items: ChangeItem[], pair: Pair, update: () => void, signal: AbortSignal): Promise<void>;
  /** An author's colour (avatars), where the host gives one. */
  color?(name: string, email: string): string | null;
  /** The history's own progress ("Reading history… 340 of ~1,200 edits"), as the host reads it: subscribed once. */
  onProgress?(f: (text: string, done?: number, total?: number) => void): void;
  /** A version's first parent where the graph has not read it yet. */
  firstParentOf?(id: string): string | null;
  /** The newest tag (Overleaf's label) where the graph may not have read it yet. */
  lastTag?(): Promise<{ id: string; name: string } | null>;
}

/** A change's place on the diff's pages: page `k` (from 0), its box and its deleted part's (PDF points from the page's top left: x0, y0, x1, y1), change `n` (from 1). */
export interface DiffMark {
  n: number;
  k: number;
  box: [number, number, number, number];
  del?: [number, number, number, number];
}

/** A page's marks as Changes knows them: `gen` the changes they answer (-1: none yet), `asked` an answer coming (`coming` it, `failed` if the asking failed); `ms` the last known meanwhile. */
interface PageMarks {
  gen: number;
  ms: DiffMark[];
  asked: boolean;
  coming?: Promise<void>;
  failed?: boolean;
}

/** What the popover drives: a diff typeset on a session of its own, shown or not. */
export interface ChangesRunner {
  /** Diff `p`: its changes (the runner's own count as edits change them: `count`). */
  start(p: Pair, look: ChangesDiffLook, hide: boolean, say: (busy: string, done?: number, total?: number) => void, count: (changes: DiffChange[]) => void): Promise<DiffChange[]>;
  /** The diff's pages shown, or the current version's. */
  show(diff: boolean): void;
  /** Change `k` (from 1) shown. */
  goto(k: number): void;
  /** The look changed: diffed again. */
  restyle(look: ChangesDiffLook, hide: boolean): void;
  stop(): void;
  download?(what: "pdf" | "tex"): void;
  /** The changes' places on page `k` of the diff's pages (asked the first time the pointer is on it, kept till the diff changes). */
  marks?(k: number): DiffMark[] | Promise<DiffMark[]>;
  /** The editor at change `n` (from 1), in its file. */
  source?(n: number): void;
}

/** The panel's part Changes lives in. */
export interface ChangesPanel {
  /** The window the popover goes in (its tokens colour it). */
  win: HTMLElement;
  root: ShadowRoot;
  /** The prefs kept, and keeping them. */
  prefs(): Partial<ChangesPrefs> | undefined;
  savePrefs(p: ChangesPrefs): void;
  msg(t: string, err?: boolean): void;
  /** The panel's Settings opened at `at` (Changes' "Diff" or "Blame"), where it has them. */
  settings?(at: string): void;
  /** The pages, and their size in points: the diff's marks on them answer the pointer (deleted text's card, the right-click menu). */
  stage?: HTMLElement;
  pageSize?(): { w: number; h: number };
}

/** How long ⚙ marks the look (its animation). */
const LOOK_MARK_MS = 1100;

export const CHANGES_CSS = `
/* (right to left, i18n: code, keys, file names and TeX's own words keep their direction; a message takes its own; arrows that point the way through a list turn round) */
pre, code, kbd, .phx-excerpt, .phx-place, .phx-code, .where, .k { unicode-bidi: isolate; }
pre, .phx-excerpt { direction: ltr; text-align: left; }
.phx-msg > span:last-child, .diag .text, .ctip .txt, .srow .val { unicode-bidi: plaintext; text-align: start; }
.chg-pop:dir(rtl) .ends .arrow, .chg-pop:dir(rtl) .nav button { display: inline-block; transform: scaleX(-1); }
${COMMITS_CSS}
.chg-pop { --phc-bg: var(--ph-menu, var(--ph-bar)); --phc-fg: var(--ph-fg); --phc-muted: var(--ph-fg2); --phc-line: var(--ph-border);
  --phc-chip: var(--ph-hover); --phc-chip2: color-mix(in srgb, var(--ph-fg) 12%, var(--phc-bg)); --phc-focus: var(--ph-link, var(--ph-accent));
  --phc-sel: color-mix(in srgb, var(--phc-focus) 13%, transparent); --phc-aim: color-mix(in srgb, var(--phc-focus) 60%, transparent);
  --phc-danger: var(--ph-danger, #c23a2f);
  position: fixed; z-index: 24; /* (under the panel's dialogs (25) and menus (31), over its pages) */ width: min(var(--chg-w, 380px), calc(100vw - 16px)); max-height: min(680px, var(--chg-h, calc(100vh - 70px))); display: flex; flex-direction: column;
  /* (opaque whatever the host's menu colour is: one with alpha let the page show through it) */
  background: linear-gradient(var(--phc-bg), var(--phc-bg)), var(--ph-stage-solid, Canvas); color: var(--phc-fg); border: 1px solid var(--phc-line); border-radius: 12px; box-shadow: 0 10px 30px rgb(15 25 40 / 22%);
  font: 13px/1.4 var(--ph-font, "Noto Sans", system-ui, sans-serif); transform-origin: top right; transition: opacity .15s, transform .15s; }
.chg-pop[hidden] { display: flex; opacity: 0; transform: scale(.97); pointer-events: none; visibility: hidden; }
.chg-pop::before { content: ""; position: absolute; top: -6px; right: var(--chg-arrow, 40px); width: 10px; height: 10px; background: var(--phc-bg); border-inline-start: 1px solid var(--phc-line); border-top: 1px solid var(--phc-line); transform: rotate(45deg); }
/* (its placing's properties are its own and its pointer's: not inherited past its children, so a placing restyles
   them, not Blame's lists in them, 25 ms of each placing under a moving pointer) */
.chg-pop > * { flex: none; --chg-w: initial; --chg-h: initial; --chg-arrow: initial; }
.chg-pop > .body { flex: 1 1 auto; min-height: 96px; overflow: auto; overscroll-behavior: contain; }
.chg-pop { container: chgpop / inline-size; }
.chg-pop button { font: inherit; color: inherit; }
.chg-pop button:focus-visible, .chg-pop input:focus-visible, .chg-pop [tabindex]:focus-visible { outline: 2px solid var(--phc-focus); outline-offset: 1px; }
.chg-pop .ph { padding: 10px 12px 12px; display: grid; gap: 10px; border-bottom: 1px solid var(--phc-line); }
/* (the title centred over the popover, ⚙ and ✕ at the right: two even sides, nothing held empty on the left) */
.chg-pop .ttl { display: grid; grid-template-columns: 1fr auto 1fr; align-items: center; gap: 4px; }
.chg-pop .ttl h2 { margin: 0; font-size: 14px; text-align: center; grid-column: 2; }
.chg-pop .ttl .acts { grid-column: 3; justify-self: end; display: flex; gap: 4px; }
.chg-pop .ib2 { border: 0; background: transparent; color: var(--phc-muted); width: 28px; height: 28px; border-radius: 6px; cursor: pointer; font-size: 15px; display: grid; place-items: center; }
.chg-pop .ib2:hover, .chg-pop .ib2[aria-pressed="true"] { background: var(--phc-chip); color: var(--phc-fg); }
.chg-pop .seg { display: grid; grid-auto-flow: column; grid-auto-columns: 1fr; background: var(--phc-chip); border-radius: 8px; padding: 2px; }
.chg-pop .seg button { font-size: 12.5px; font-weight: 600; border: 0; background: transparent; color: var(--phc-muted); padding: 6px 6px; border-radius: 6px; cursor: pointer; transition: background .15s, color .15s; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
.chg-pop .seg button[aria-pressed="true"] { background: var(--phc-bg); color: var(--phc-fg); box-shadow: 0 1px 2px rgb(0 0 0 / 18%); }
.chg-pop .seg.small button { font-weight: 500; font-size: 12px; padding: 4px 6px; }
.chg-pop .ends { display: grid; grid-template-columns: minmax(0, 1fr) 18px minmax(0, 1fr); align-items: end; gap: 6px; }
.chg-pop .ends .arrow { text-align: center; color: var(--phc-muted); padding-bottom: 14px; }
.chg-pop .end { display: grid; gap: 3px; min-width: 0; }
.chg-pop .lab { font-weight: 600; font-size: 10px; letter-spacing: .08em; text-transform: uppercase; color: var(--phc-muted); }
.chg-pop .field { display: flex; align-items: center; gap: 6px; border: 1px solid var(--phc-line); background: var(--phc-chip); border-radius: 7px; padding: 5px 6px 5px 8px; min-width: 0; cursor: pointer; height: 46px; transition: border-color .15s, box-shadow .15s; text-align: start; }
.chg-pop .field:hover { border-color: var(--phc-focus); }
.chg-pop .field.picking { border-color: var(--phc-focus); box-shadow: 0 0 0 2px var(--phc-sel); }
.chg-pop .field .tx { display: grid; min-width: 0; flex: 1; }
.chg-pop .field .tx b { font-weight: 500; font-size: 12.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.chg-pop .field .tx code { font: 500 11px ui-monospace, "DM Mono", monospace; color: var(--phc-muted); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.chg-pop .field.flash .tx { animation: chg-flash .25s ease-out; }
@keyframes chg-flash { from { opacity: .2; transform: translateY(3px); } }
.chg-pop .field .clr { border: 0; background: transparent; color: var(--phc-muted); width: 20px; height: 20px; border-radius: 4px; cursor: pointer; flex: none; }
.chg-pop .field .clr:hover { background: var(--phc-chip2); color: var(--phc-fg); }
.chg-pop .field .chev { color: var(--phc-muted); font-size: 11px; flex: none; }
.chg-pop .field .ph2 { color: var(--phc-muted); font-weight: 500; }
.chg-pop .sub { font-size: 12px; color: var(--phc-muted); margin: 0; text-align: center; }
/* (the progress line floats over the bottom of the list: the rows under the pointer never move as it comes and goes) */
.chg-pop .prog { position: absolute; z-index: 3; left: 8px; right: 8px; bottom: 8px; padding: 6px 10px 7px; border: 1px solid var(--phc-line); border-radius: 8px; background: var(--phc-bg); box-shadow: 0 4px 14px rgb(15 25 40 / 16%); font-size: 12px; color: var(--phc-muted); display: grid; gap: 5px; }
.chg-pop:has(> .foot) .prog { bottom: 44px; }
.chg-pop .prog:not(.err) { pointer-events: none; }
.chg-pop:has(> .prog:not([hidden]):not(.err)) > .body { padding-bottom: 48px; }
.chg-pop .prog[hidden] { display: none; }
.chg-pop .track { height: 3px; border-radius: 2px; background: var(--phc-chip2); overflow: hidden; position: relative; }
.chg-pop .track i { position: absolute; left: 0; top: 0; bottom: 0; background: var(--ph-progress, var(--phc-focus)); border-radius: 2px; transition: width .2s; }
.chg-pop .track.ind i { width: 30%; animation: chg-ind 1.2s ease-in-out infinite; }
@keyframes chg-ind { from { left: -30%; } to { left: 100%; } }
/* (an error stays in the flow: it waits for Try again, its words never over the rows) */
.chg-pop .prog.err { color: var(--phc-danger); position: static; order: 0; margin: 8px 8px 0; box-shadow: none; }
.chg-pop .prog .again { justify-self: start; border: 1px solid var(--phc-line); background: var(--phc-bg); border-radius: 999px; padding: 1px 10px; cursor: pointer; font-size: 12px; color: var(--phc-fg); }
.chg-pop .foot { border-top: 1px solid var(--phc-line); padding: 6px 10px; height: 42px; box-sizing: border-box; display: grid; grid-template-columns: minmax(max-content, 1fr) minmax(0, max-content) minmax(max-content, 1fr); gap: 8px; align-items: center; font-size: 12px; color: var(--phc-muted); }
.chg-pop .foot .count { min-width: 0; overflow: hidden; text-overflow: ellipsis; text-align: center; font-variant-numeric: tabular-nums; white-space: nowrap; }
.chg-pop .seg.tiny { justify-self: start; }
.chg-pop .seg.tiny button { font-size: 11.5px; font-weight: 500; padding: 3px 8px; }
.chg-pop .seg button:disabled { opacity: .45; cursor: default; }
.chg-pop .primary { display: block; margin: 12px auto 0; border: 0; background: var(--phc-focus); color: #fff !important; border-radius: 7px; padding: 6px 14px; font-weight: 600; font-size: 12.5px; cursor: pointer; }
.chg-pop .primary:hover { filter: brightness(1.08); }
/* (the look: the mode's few settings, at the top of its list, always open; ⚙ comes here and marks it a moment) */
.chg-pop .look { padding: 10px 12px; border-bottom: 1px solid var(--phc-line); display: grid; gap: 7px; }
.chg-pop .look.mark { animation: chg-mark ${LOOK_MARK_MS}ms ease-out; }
@keyframes chg-mark { from, 35% { background: var(--phc-sel); box-shadow: inset 3px 0 0 var(--phc-focus); } }
.chg-pop .look .opt2 { grid-template-columns: 92px minmax(0, 1fr); gap: 6px; }
.chg-pop .look .lab2 { font-size: 12.5px; color: var(--phc-muted); }
.chg-pop .look .all { justify-self: end; font-size: 12px; }
.chg-pop .look .ramp { justify-content: flex-start; margin-inline-start: 98px; }
@container chgpop (max-width: 330px) { .chg-pop .look .opt2 { grid-template-columns: 1fr; } .chg-pop .look .ramp { margin-inline-start: 0; } }
.chg-pop .look .swatches { gap: 4px; }
.chg-pop .look .swb { padding: 3px 6px; }
/* (a commit's row and its Skip beside it; skipped: muted, struck, said, Skip pressed to take it back) */
.chg-pop .crw { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: 4px; }
.chg-pop .crw .crow { width: auto; min-width: 0; }
.chg-pop .crow:disabled { cursor: default; }
.chg-pop .skipb { border: 1px solid var(--phc-line); background: transparent; color: var(--phc-muted); border-radius: 999px; padding: 1px 8px; font-size: 11px; cursor: pointer; white-space: nowrap; }
.chg-pop .skipb:hover { color: var(--phc-fg); border-color: var(--phc-focus); }
.chg-pop .skipb[aria-pressed="true"] { background: var(--phc-chip2); color: var(--phc-fg); }
.chg-pop .crw.skipped .crow { opacity: .6; }
.chg-pop .crw.skipped .crow .s { text-decoration: line-through; }
.chg-pop .crw .tag { font-size: 10.5px; text-transform: uppercase; letter-spacing: .05em; color: var(--phc-muted); border: 1px solid var(--phc-line); border-radius: 4px; padding: 0 4px; margin-inline-start: 4px; }
.chg-pop .dls { display: flex; gap: 10px; }
/* (under From → To while a diff is chosen: Stop comparing, a filled button in the diff's deletion colour, the row's
   whole width; the diff's downloads in a row under it once it is made) */
.chg-pop .cmpacts { display: grid; gap: 6px; margin-top: 2px; font-size: 12.5px; }
.chg-pop .cmpacts .stop { width: 100%; border: 0; background: var(--chg-del, #bb1b1b); color: #fff; border-radius: 7px; padding: 6px 10px; cursor: pointer; font: inherit; font-weight: 600; white-space: nowrap; transition: filter .12s; }
.chg-pop .cmpacts .stop:hover { filter: brightness(1.12); }
.chg-pop .cmpacts .stop:active { filter: brightness(.92); }
.chg-pop .cmpacts .stop:focus-visible { outline: 2px solid var(--phc-focus); outline-offset: 2px; }
.chg-pop .cmpacts .dls { justify-content: center; align-items: center; gap: 8px; color: var(--phc-muted); white-space: nowrap; }
.chg-pop .lnk { border: 0; background: transparent; color: var(--phc-focus); padding: 0; cursor: pointer; font-size: 12.5px; text-decoration: underline; text-underline-offset: 2px; }
.chg-pop .lnk:disabled { color: var(--phc-muted); text-decoration: none; cursor: default; }
.chg-pop .filters .hd { margin-inline-start: auto; font-size: 12px; color: var(--phc-muted); white-space: nowrap; flex: none; }
.chg-pop .preview.bars { box-shadow: inset 3px 0 0 var(--chg-add); padding-inline-start: 14px; }
.chg-pop .foot .r { justify-self: end; }
.chg-pop .nav { display: inline-flex; gap: 2px; align-items: center; }
.chg-pop .nav button { border: 0; background: transparent; width: 28px; height: 26px; border-radius: 6px; cursor: pointer; font-size: 15px; color: var(--phc-fg); }
.chg-pop .nav button:hover { background: var(--phc-chip); }
.chg-pop .nav button:disabled { opacity: .35; cursor: default; }
.chg-pop .toggle { display: inline-flex; gap: 6px; align-items: center; cursor: pointer; }
.chg-pop .pickhead { display: grid; grid-template-columns: 1fr auto; align-items: center; gap: 8px; padding: 10px 12px 6px; }
.chg-pop .pickhead b { font-size: 13px; }
.chg-pop .look.folded { display: none; }
.chg-pop .boff { display: flex; padding: 8px 12px; border-bottom: 1px solid var(--phc-line); }
/* (Stop Blame as Stop comparing: filled, the row's width) */
.chg-pop .boff .stop { width: 100%; border: 0; background: var(--chg-del, #bb1b1b); color: #fff; border-radius: 7px; padding: 6px 10px; cursor: pointer; font: inherit; font-size: 12.5px; font-weight: 600; white-space: nowrap; transition: filter .12s; }
.chg-pop .boff .stop:hover { filter: brightness(1.12); }
.chg-pop .boff .stop:active { filter: brightness(.92); }
.chg-pop .boff .stop:focus-visible { outline: 2px solid var(--phc-focus); outline-offset: 2px; }
.chg-pop .done { border: 1px solid var(--phc-line); background: var(--phc-chip); border-radius: 7px; padding: 4px 12px; cursor: pointer; font-size: 12.5px; font-weight: 600; }
.chg-pop .quick { display: flex; gap: 6px; flex-wrap: wrap; padding: 2px 12px 10px; border-bottom: 1px solid var(--phc-line); }
.chg-pop .qb { font-size: 12px; border: 1px solid var(--phc-line); background: var(--phc-bg); border-radius: 999px; padding: 3px 10px; cursor: pointer; }
.chg-pop .qb:hover { border-color: var(--phc-focus); }
.chg-pop .hint { padding: 8px 12px; font-size: 12px; color: var(--phc-muted); border-bottom: 1px solid var(--phc-line); min-height: 34px; }
.chg-pop .hint b { color: var(--phc-fg); font-weight: 600; }
/* (wrapped, never scrolled: scrolled with its scrollbar hidden, Hide deletions was cut off at a narrow popover's edge) */
.chg-pop .filters { display: flex; flex-wrap: wrap; gap: 6px; padding: 8px 12px; border-bottom: 1px solid var(--phc-line); align-items: center; }
.chg-pop .fchip { font-size: 12px; border: 1px solid var(--phc-line); background: var(--phc-bg); border-radius: 999px; padding: 2px 9px; cursor: pointer; display: inline-flex; gap: 5px; align-items: center; white-space: nowrap; flex: none; transition: opacity .15s; }
.chg-pop .fchip[aria-pressed="false"] { opacity: .45; }
.chg-pop .fchip small { color: var(--phc-muted); font-size: inherit; }
.chg-pop .grp { padding: 10px 12px 2px; font-size: 11px; font-weight: 600; letter-spacing: .06em; text-transform: uppercase; color: var(--phc-muted); display: flex; justify-content: space-between; gap: 8px; }
.chg-pop .grp span:first-child { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
/* (the kinds one column as wide as the longest shown: a fixed 60 px put BIBLIOGRAPHY over its text) */
.chg-pop .rows { display: grid; grid-template-columns: max-content minmax(0, 1fr); }
.chg-pop .rows > * { grid-column: 1 / -1; }
.chg-pop .citem { display: grid; grid-template-columns: subgrid; gap: 2px 8px; width: 100%; text-align: start; border: 0; border-inline-start: 3px solid transparent; background: transparent; padding: 7px 12px 7px 9px; cursor: pointer; transition: background .15s; }
.chg-pop .citem.new { animation: phc-in .2s ease-out both; }
.chg-pop .citem:hover { background: var(--phc-chip); }
.chg-pop .citem.cur { background: var(--phc-sel); border-inline-start-color: var(--phc-focus); }
.chg-pop .citem .k { font-weight: 600; font-size: 10px; text-transform: uppercase; letter-spacing: .04em; color: var(--phc-muted); padding-top: 3px; }
.chg-pop .citem .w { min-width: 0; overflow-wrap: anywhere; }
.chg-pop .citem .w small { color: var(--phc-muted); display: flex; gap: 5px; align-items: center; flex-wrap: wrap; font-size: 11.5px; }
.chg-pop .citem del { color: var(--chg-del, #bb1b1b); }
.chg-pop .citem ins { color: var(--chg-add, #1347ae); text-decoration: none; }
.chg-pop .hidedel .citem del { display: none; }
.chg-pop .av { width: 16px; height: 16px; border-radius: 50%; display: inline-grid; place-items: center; font: 700 8px system-ui, sans-serif; color: #fff; flex: none; }
.chg-pop .av.sm { width: 13px; height: 13px; font-size: 6px; }
.chg-pop .refp { font: 600 10.5px ui-monospace, monospace; border-radius: 5px; padding: 0 5px; border: 1px solid currentColor; color: var(--phc-g1, #c2410c); }
.chg-pop .empty { padding: 22px 14px; color: var(--phc-muted); text-align: center; }
.chg-pop .empty b { display: block; color: var(--phc-fg); font-weight: 600; margin-bottom: 4px; }
.chg-pop .skrow { display: grid; grid-template-columns: 60px 1fr; gap: 8px; padding: 9px 12px; }
.chg-pop .bone { display: block; height: 9px; border-radius: 4px; background: var(--phc-chip2); margin: 3px 0; animation: phc-shimmer 1.2s ease-in-out infinite; }
.chg-pop .sec { padding: 10px 12px; border-bottom: 1px solid var(--phc-line); display: grid; gap: 8px; }
.chg-pop .sec:last-child { border-bottom: 0; }
.chg-pop .sec h3 { margin: 0; font-size: 11px; letter-spacing: .06em; text-transform: uppercase; color: var(--phc-muted); display: flex; justify-content: space-between; }
.chg-pop .prow, .chg-pop .crow { display: grid; gap: 8px; align-items: center; border: 0; background: transparent; text-align: start; padding: 5px 4px; border-radius: 6px; cursor: pointer; grid-template-columns: auto minmax(0, 1fr) auto; width: 100%; transition: background .15s; }
.chg-pop .prow:hover, .chg-pop .crow:hover { background: var(--phc-chip); }
.chg-pop .prow.sel, .chg-pop .crow.sel { background: var(--phc-sel); }
.chg-pop .prow .nm { display: grid; gap: 3px; min-width: 0; font-size: 13px; }
.chg-pop .bar6 { height: 6px; border-radius: 3px; background: var(--phc-chip2); overflow: hidden; }
.chg-pop .bar6 i { display: block; height: 100%; transition: width .25s; }
.chg-pop .ct { font: 500 12px ui-monospace, monospace; color: var(--phc-muted); font-variant-numeric: tabular-nums; }
.chg-pop .crow .s { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 13px; }
.chg-pop .crow small { color: var(--phc-muted); font-size: 11.5px; }
.chg-pop .crow code { font: 500 11px ui-monospace, monospace; }
.chg-pop .sw { width: 4px; height: 28px; border-radius: 2px; }
.chg-pop .sw.hatch { background: repeating-linear-gradient(0deg, #99a3ad 0 3px, transparent 3px 6px) !important; }
.chg-pop .ramp { display: flex; gap: 4px; align-items: center; font-size: 11px; color: var(--phc-muted); justify-content: center; }
.chg-pop .ramp i { width: 26px; height: 8px; border-radius: 2px; display: inline-block; }
.chg-pop .set { padding: 2px 12px 12px; display: grid; gap: 10px; }
.chg-pop .set h3 { margin: 10px 0 0; font-size: 11px; letter-spacing: .06em; text-transform: uppercase; color: var(--phc-muted); }
.chg-pop .opt2 { display: grid; grid-template-columns: 108px minmax(0, 1fr); gap: 8px; align-items: center; font-size: 12.5px; }
.chg-pop .note2 { margin: -4px 0 0 116px; font-size: 12px; color: var(--phc-muted); }
/* (the look's choices sized by their words, the spare width shared: "Underline", "Side by side" whole) */
.chg-pop .opt2 .seg { grid-auto-columns: auto; }
@container chgpop (max-width: 330px) { .chg-pop .opt2 { grid-template-columns: 1fr; gap: 4px; } .chg-pop .note2 { margin-inline-start: 0; } }
.chg-pop .swatches { display: flex; gap: 6px; flex-wrap: wrap; }
.chg-pop .swb { border: 1px solid var(--phc-line); background: var(--phc-bg); border-radius: 8px; padding: 4px 8px; cursor: pointer; display: inline-flex; gap: 6px; align-items: center; font-size: 12px; }
.chg-pop .swb[aria-pressed="true"] { border-color: var(--phc-focus); box-shadow: 0 0 0 2px var(--phc-sel); }
.chg-pop .swb i { width: 12px; height: 12px; border-radius: 3px; display: inline-block; }
.chg-pop .skips { display: grid; gap: 4px; font-size: 12px; max-height: 150px; overflow: auto; }
.chg-pop .skips code { font: 500 11px ui-monospace, monospace; color: var(--phc-muted); }
.chg-pop .skips small { color: var(--phc-muted); }
.chg-pop .skips label { display: flex; gap: 6px; align-items: baseline; cursor: pointer; }
/* (the list across the whole width, under its label; a long row wraps, its whole text in its title too) */
.chg-pop .opt2.wide { grid-template-columns: 1fr; align-items: start; gap: 4px; }
.chg-pop .skips label span { overflow-wrap: anywhere; }
.chg-pop .preview { border: 1px solid var(--phc-line); border-radius: 8px; padding: 10px 12px; background: #fff; color: #111; font: 15px/1.5 "STIX Two Text", "Latin Modern Roman", "Times New Roman", serif; }
.chg-pop .preview .ins { color: var(--chg-add); }
.chg-pop .preview .dl { color: var(--chg-del); }
.chg-pop .preview.i-wavy .ins { text-decoration: underline wavy 1px; text-underline-offset: 3px; }
.chg-pop .preview.i-line .ins { text-decoration: underline 1.5px; text-underline-offset: 3px; }
.chg-pop .preview.i-mark .ins { background: color-mix(in srgb, var(--chg-add) 16%, transparent); border-radius: 2px; }
.chg-pop .preview.d-strike .dl { text-decoration: line-through; }
.chg-pop .preview.d-mark .dl { text-decoration: line-through; background: color-mix(in srgb, var(--chg-del) 14%, transparent); border-radius: 2px; }
.chg-pop .preview.d-caret .dl { font-size: 0; }
.chg-pop .preview.d-caret .dl::after { content: "‸"; font-size: 15px; color: var(--chg-del); font-weight: 700; }
.chg-pop .reset { justify-self: center; border: 0; background: transparent; color: var(--phc-focus); cursor: pointer; font-size: 12px; }
.chg-pop .grip { position: absolute; left: 0; top: 0; bottom: 0; width: 6px; cursor: col-resize; z-index: 3; }
@media (prefers-reduced-motion: reduce) { .chg-pop, .chg-pop * { transition: none !important; animation: none !important; } }
`;

/** The card for deleted text the pages do not show (Caret only, Hide deletions): Blame's card's look (.blcard). */
export const DELETED_CSS = `
.blcard.delcard .dtx { margin-top: 4px; color: var(--chg-del, #bb1b1b); text-decoration: line-through; text-decoration-thickness: 1px; overflow-wrap: anywhere; display: -webkit-box; -webkit-line-clamp: 4; -webkit-box-orient: vertical; overflow: hidden; }
`;

/** The ± Changes button's count (in the panel's bar, or a host's toolbar). */
export const CHANGES_BUTTON_CSS = `
.chg-badge { font: 600 11px ui-monospace, monospace; background: var(--ph-link, var(--ph-accent)); color: #fff; border-radius: 999px; padding: 0 6px; line-height: 16px; display: inline-block; min-width: 8px; text-align: center; }
.chg-badge:empty { display: none; }
/* (a diff on the pages, the popover closed: a chip beside the button, "Comparing v8" (a click opens the popover) and
   ✕ Stop, filled in the diff's deletion colour as the popover's Stop comparing; narrow, ✕ Stop alone) */
.chg-chip { display: inline-flex; align-items: stretch; flex: none; height: 24px; margin-inline-start: 4px; vertical-align: middle; border-radius: 7px; overflow: hidden;
  box-shadow: inset 0 0 0 1px var(--chg-chip-line, color-mix(in srgb, currentColor 28%, transparent)); font-size: 12px; line-height: 1; white-space: nowrap; }
.chg-chip[hidden] { display: none !important; }
.chg-chip button { all: unset; box-sizing: border-box; display: inline-flex; align-items: center; gap: 4px; padding: 0 8px; cursor: pointer; font: inherit; font-size: 12px; white-space: nowrap; }
.chg-chip .chg-chip-open { color: inherit; max-width: 16em; }
.chg-chip .chg-chip-open b { font-weight: 600; overflow: hidden; text-overflow: ellipsis; max-width: 10em; }
.chg-chip .chg-chip-open:hover { background: color-mix(in srgb, currentColor 10%, transparent); }
.chg-chip .chg-chip-x { background: var(--chg-del, #bb1b1b); color: #fff; font-weight: 600; }
.chg-chip .chg-chip-x:hover { filter: brightness(1.12); }
.chg-chip button:focus-visible { outline: 2px solid var(--ph-link, var(--ph-accent, #1f6feb)); outline-offset: -2px; }
/* (a diff left on the pages, the popover closed: the button says so, in the accent, till Stop comparing) */
.chg-comparing { background: color-mix(in srgb, var(--ph-link, var(--ph-accent, #1f6feb)) 14%, transparent) !important; box-shadow: inset 0 0 0 1.5px var(--ph-link, var(--ph-accent, #1f6feb)) !important; border-radius: 6px; }
.chg-badge.tick { animation: chg-tick .2s ease-out; }
@keyframes chg-tick { from { transform: scale(1.35); } }
@media (prefers-reduced-motion: reduce) { .chg-badge.tick { animation: none; } }
`;

/** Okabe–Ito by a name's hash (an avatar's colour where the host gives none). */
function hashColor(key: string): string {
  let h = 0x811c9dc5;
  for (const b of new TextEncoder().encode(key.toLowerCase())) h = Math.imul(h ^ b, 0x01000193) >>> 0;
  return AUTHOR_COLORS[h % AUTHOR_COLORS.length];
}

const reduced = () => typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;

/** The ± Changes popover. */
export class Changes {
  private p: ChangesPanel;
  private host: ChangesHost;
  private blame: Blame | null;
  readonly el: HTMLElement;
  /** The popover open (its button pressed): its mode's marks on the pages while it is. */
  open = false;
  mode: "diff" | "blame";
  private look: ChangesDiffLook;
  hide: boolean;
  private kinds: Set<string>;
  /** The picker shown, opened from which field. */
  private pick: "from" | "to" | null = null;
  private pair: Pair | null = null;
  /** The pair whose diff is shown (its changes), and the diff's state. */
  private ran: Pair | null = null;
  private items: ChangeItem[] = [];
  private busy = "";
  private prog: [number, number] | undefined;
  private error = "";
  private cur = -1;
  /** Which pages the diff shows: its marked-up document's, or the current version's (D). */
  private pages: "diff" | "current" = "diff";
  /** Blame asked for (its half clicked) in this visit: worked out again when the popover opens. */
  private blameAsked = false;
  private graph: Commits | null = null;
  private anchors: HTMLElement[] = [];
  private anchor: HTMLElement | null = null;
  private badges: HTMLElement[] = [];
  /** The chips beside the buttons while a diff is on the pages, the popover closed: "Comparing v8", ✕ Stop. */
  private chips: HTMLElement[] = [];
  private attrAbort: AbortController | undefined;
  private histProgress: { text: string; done?: number; total?: number } | null = null;
  private seenItems = new Set<string>();
  private lastCount = -1;
  private width: number | null = null;
  /** Its right edge as dragged wider from the left (the grip): held there, the left edge at the pointer, until it closes. */
  private heldRight: number | null = null;
  /** The look's options shown (⚙), else folded away. */
  private lookOpen = false;
  /** When ⚙ last marked the look (performance.now()): a redraw within its mark marks the one drawn, where the mark was. */
  private lookMarked = -Infinity;
  /** Redraws held while a press in it is down (its click kept). */
  private hold!: PressHold;
  /** The pointer on it: not moved under the pointer (placed once it leaves; `placeOwed`). */
  private over = false;
  private placeOwed = false;
  private blameSig = "";

  constructor(p: ChangesPanel, host: ChangesHost, blame: Blame | null) {
    this.p = p;
    this.host = host;
    this.blame = blame;
    this.mode = host.diff ? "diff" : "blame";
    this.look = { ...DIFF_LOOK };
    this.hide = false;
    this.kinds = new Set(KINDS);
    // (in a shadow root of its own inside the panel's window: the window's tokens (--ph-*) reach it,
    // its rules (.body, .row, .seg, …) do not)
    const box = document.createElement("div");
    box.id = "chg";
    const shadow = box.attachShadow({ mode: "open" });
    const style = document.createElement("style");
    style.textContent = CHANGES_CSS;
    this.el = document.createElement("div");
    this.el.className = "chg-pop";
    this.el.hidden = true;
    this.el.setAttribute("role", "dialog");
    this.el.setAttribute("aria-label", tr("changes.changes"));
    shadow.append(style, this.el);
    p.win.append(box);
    this.hold = new PressHold(this.el);
    this.el.addEventListener("pointerenter", () => void (this.over = true));
    this.el.addEventListener("pointerleave", () => {
      this.over = false;
      if (!this.placeOwed || typeof ResizeObserver !== "function") return void (this.placeOwed && this.follow());
      // (placed after the next layout, as its observers place it, not in the pointer's event: there, its
      // reads made the layout at once, 26 ms of a 70 ms task on Blame's coloured pages, under a moving pointer)
      const once = new ResizeObserver(() => {
        once.disconnect();
        if (!this.over && this.placeOwed) this.follow();
      });
      once.observe(this.el);
    });
    // (Blame's state: its progress line at once; the lists drawn again only when what they show changed,
    // in place: the head, the look and the scroll left as they are)
    blame?.onState(() => {
      if (this.mode === "blame") this.badge();
      if (this.mode !== "blame" || !this.open) return;
      this.renderProg();
      const s = blame.summary();
      const sig = JSON.stringify([this.blameAsked, s.lines, s.unit, !!s.busy && !s.lines, !!s.error && !s.lines, s.waiting, s.files, s.people.map((p) => [p.key, p.n, p.color]), s.commits.map((c) => [c.c, c.n, c.color, c.via]), blame.focusP, blame.focusC, blame.look.color, blame.look.ages]);
      if (sig === this.blameSig) return;
      this.blameSig = sig;
      const focus = this.focusKey();
      this.renderBody();
      this.refocus(focus);
    });
    host.onProgress?.((text, done, total) => {
      this.histProgress = text ? { text, done, total } : null;
      if (this.open) this.renderProg();
    });
    // (Esc: a first end, the picker, then closed; ] [ and N, Shift+N step through the changes; D: the diff's pages or the current ones)
    p.root.addEventListener("keydown", (e) => this.key(e as KeyboardEvent));
    document.addEventListener("keydown", (e) => {
      if (e.composedPath().includes(p.win)) return;
      this.key(e);
    });
    // (a press outside closes it: anywhere on the page, the host's too (the path crosses the shadow roots); not on
    // its buttons (theirs is the toggle), a dialog of the panel's open over it (Settings), Blame's card, or the
    // pages while Blame waits for a click there. A press, not a click: a drag begun inside it and let go outside
    // is no press outside)
    document.addEventListener("pointerdown", (e) => {
      if (!this.open) return;
      const path = e.composedPath();
      if (path.includes(this.el) || this.anchors.some((a) => path.includes(a))) return;
      if (path.some((n) => n instanceof Element && (n.matches(".dialog, .blcard, .phx-ctx, .tip") || n.id === "chg"))) return;
      if (this.mode === "blame" && this.blameAsked && this.blame?.takesPress(path)) return;
      this.setOpen(false, undefined, false);
    }, { capture: true });
    // (the pane resized: placed again, within it)
    addEventListener("resize", () => this.follow());
    // (the browser tab shown again: what was "not saved yet" may be saved now)
    document.addEventListener("visibilitychange", () => document.visibilityState === "visible" && this.historyMoved());
    if (typeof ResizeObserver === "function") new ResizeObserver(() => this.follow()).observe(p.win);
    if (p.stage) this.pagesWired(p.stage);
    this.applyColors();
    this.kept(p.prefs());
  }

  /** The settings as kept (the panel's prefs, read once loaded). */
  kept(k: Partial<ChangesPrefs> | undefined): void {
    if (!k) return;
    if (k.mode) this.mode = k.mode === "blame" && this.blame ? "blame" : this.host.diff ? "diff" : "blame";
    this.look = { ...DIFF_LOOK, ...k.diff };
    this.hide = !!k.hide;
    // (a "folded" kept by the build that had a fold: gone, never read; the next save drops it, this one at once)
    if ("folded" in k) queueMicrotask(() => this.save());
    this.kinds = new Set(k.kinds?.length ? k.kinds : KINDS);
    if (this.blame && k.blame) {
      // (a style kept as "wash", Highlight's first name: read as Highlight, and kept so from now on)
      const was = (k.blame as { style?: string }).style === "wash";
      this.blame.look = { ...BLAME_LOOK, ...k.blame, ...(was ? { style: "highlight" as const } : {}), skip: [...(k.blame.skip ?? [])] };
      if (was) queueMicrotask(() => this.save());
    }
    this.applyColors();
    if (this.open) this.render();
  }

  /** The look kept. */
  private save(): void {
    this.p.savePrefs({ mode: this.mode, diff: this.look, blame: this.blame?.look ?? BLAME_LOOK, hide: this.hide, kinds: [...this.kinds] });
  }

  /**
   * A ± Changes button (the panel's, a host's own): a click opens the
   * popover, a second closes it; `badge` the count of changes beside it.
   * Pointing at it does nothing but say what it is.
   */
  attach(btn: HTMLElement, badge?: HTMLElement): void {
    // (a host's toolbar drawn again (Overleaf's, by React): its new button takes the old one's place, as it was)
    const was = this.anchor && !this.anchor.isConnected;
    this.anchors = [...this.anchors.filter((a) => a.isConnected), btn];
    this.badges = [...this.badges.filter((b) => b.isConnected), ...(badge ? [badge] : [])];
    btn.setAttribute("aria-haspopup", "dialog");
    // (its chip, after it: a diff on the pages, the popover closed)
    const chip = document.createElement("span");
    chip.className = "chg-chip";
    chip.hidden = true;
    chip.setAttribute("role", "group");
    chip.setAttribute("aria-label", tr("changes.comparing"));
    chip.replaceChildren(html`<button type="button" class="chg-chip-open"></button><button type="button" class="chg-chip-x" aria-label="${tr("changes.stop_comparing")}" title="${tr("changes.stop_comparing_show_current")}">${tr("changes.stop")}</button>`);
    chip.querySelector<HTMLElement>(".chg-chip-open")!.onclick = (e) => {
      e.stopPropagation();
      this.setOpen(true, btn);
    };
    chip.querySelector<HTMLElement>(".chg-chip-x")!.onclick = (e) => {
      e.stopPropagation();
      if (chip.dataset.kind === "blame") this.stopBlame();
      else this.stopComparing();
      btn.focus({ preventScroll: true });
    };
    btn.after(chip);
    this.chips = [...this.chips.filter((c) => c.isConnected), chip];
    this.applyColors();
    // (placed again as its button changes size: the count of changes coming beside its label once a diff is in
    // grew it, in a bar laid out from the right its middle moved 13 px, and the pointer was left where it had been)
    if (typeof ResizeObserver === "function") new ResizeObserver(() => this.follow()).observe(btn);
    if (was) {
      this.anchor = btn;
      this.follow();
    }
    this.badge();
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      this.setOpen(!this.open, btn);
    });
  }

  /**
   * The popover opened or closed: by its button, ✕ or Esc, nothing else (a
   * pointer moving, a click on the pages beside it). Opened, it shows what is
   * known already and starts nothing: a diff runs once a pair is chosen, Blame
   * once its half is clicked. Its marks are on the pages while it is open.
   */
  setOpen(v: boolean, at?: HTMLElement, refocus = true): void {
    if (at) this.anchor = at;
    if (v === this.open) return;
    this.open = v;
    this.el.hidden = !v;
    this.heldRight = null;
    this.over = this.placeOwed = false;
    this.anchorState();
    if (v) {
      this.render();
      this.place();
      this.marks();
      this.historyMoved();
      // (the keyboard's place: the popover's first control)
      if (at && document.activeElement === at) this.el.querySelector<HTMLElement>("[data-m][aria-pressed=true], button")?.focus({ preventScroll: true });
    } else {
      this.pick = null;
      this.letGo();
      this.marks();
      // (the keyboard back on the button that opened it)
      if (refocus && this.el.contains(this.el.getRootNode() instanceof ShadowRoot ? (this.el.getRootNode() as ShadowRoot).activeElement : null)) (this.anchor ?? this.anchors[0])?.focus({ preventScroll: true });
    }
  }

  /** Blame shown (opened, its tab, the browser tab back): the history asked whether it moved since, once (no polling). */
  private historyMoved(): void {
    if (this.open && this.mode === "blame" && this.blameAsked) this.blame?.refreshHistory();
  }

  /** The popover's box while open (Blame's card keeps clear of it), else null. */
  box(): DOMRect | null {
    return this.open ? this.el.getBoundingClientRect() : null;
  }

  /** The diff's pages asked for last (the host's pages start as the current version's). */
  private diffShown = false;

  /** Closed: ✕, Esc, a second click on the button. */
  off(): void {
    this.setOpen(false);
  }

  /** The marks of the mode shown on the pages while open (only what was asked for: a diff run, Blame clicked), else none. */
  private marks(): void {
    // (a diff stays on the pages with the popover closed, to be read with nothing over them: only Stop comparing,
    // or Current, puts the current version back)
    const diff = this.mode === "diff" && !!this.ran;
    // (Blame too stays on the pages, the popover closed, until it is turned off: closing it took its colours away)
    const blame = this.mode === "blame" && this.blameAsked;
    // (the pages back to the editor's before Blame marks them; asked only when that changes: opened with
    // no diff, nothing is asked of the host)
    const pages = diff && this.pages === "diff";
    if (pages !== this.diffShown) {
      this.diffShown = pages;
      this.host.diff?.show(pages);
      // (other pages under the pointer: their marks asked again, before a press can land on them)
      this.marksGen++;
      this.marksAhead();
    }
    this.blame?.toggle(blame);
    // (the chip with it: Blame's colours on the pages show it as a diff does)
    this.anchorState();
  }

  /** Blame's colours off the pages (the popover's Stop Blame, the chip's ✕): the pages as they are, Blame's lists kept. */
  stopBlame(): void {
    this.blameAsked = false;
    this.marks();
    if (this.open) this.render();
  }

  /**
   * Placed again as its button, the pane or the window changes, but never
   * moved under the pointer: while the pointer is on it, it stays where it
   * is (its pointer turned to the button) and is placed once the pointer
   * leaves. A double-click's first click in the
   * picker starts a diff, whose count changes the button's size; placed at
   * once, the popover moved under the pointer before the second click: by
   * 153 px on CI's runner, where the toolbar laid out again had moved the
   * button with no change of its size (so nothing placed the popover then),
   * and the second click landed on the pages beside it, which closed it.
   */
  private follow(): void {
    if (!this.open) return;
    this.placeOwed = this.over;
    this.place(this.over);
  }

  /**
   * One of its custom properties set, only if it changed: each is inherited, and setting one, even to the
   * value it has, restyles everything in the popover (Blame's lists: 50 ms of a placing that moved it 12 px).
   */
  private setVar(name: string, v: string): void {
    if (this.el.style.getPropertyValue(name) !== v) this.el.style.setProperty(name, v);
  }

  /** Under its button, within the pane (never over the button): as wide as the pane allows, its height the pane's below the button at most, scrolled inside. */
  private place(still = false): void {
    const a = this.anchor ?? this.anchors.find((x) => x.isConnected) ?? this.anchors[0];
    if (!a) return;
    const r = a.getBoundingClientRect();
    // (a fixed box is placed in its containing block, which a host's transform makes its pane: moved by where it landed.
    // Where it landed as laid out, not as drawn: opening, it grows from scale(.97) (from its transform-origin), and
    // its drawn box, 3% small, read as moved (nudged a few px each time it opened) and gave the pointer a box 12 px
    // narrow. Its size is offsetWidth's; its place, the drawn one less the scale's shift about the origin)
    const laid = () => {
      const r0 = this.el.getBoundingClientRect(), W = this.el.offsetWidth;
      const sc = W ? r0.width / W : 1, [ox, oy] = getComputedStyle(this.el).transformOrigin.split(" ").map(parseFloat);
      return { left: r0.left - (ox || 0) * (1 - sc), top: r0.top - (oy || 0) * (1 - sc), width: W };
    };
    let left: number, w: number, at: { left: number; top: number; width: number };
    if (still) {
      // (the pointer on it: kept where it is, only its pointer turned to the button (follow))
      at = laid();
      (left = at.left), (w = at.width);
    } else {
      const pane = this.p.win.getBoundingClientRect();
      const lo = Math.max(0, pane.left), hi = Math.min(innerWidth, pane.right > lo ? pane.right : innerWidth);
      // (narrow: about a third of the pages at most, the rest of them readable beside it; under its button, centred
      // on it as the pane allows, so its pointer is at the button: docked to the pane's right side, it pointed at
      // whatever the toolbar had there (Overleaf's ± Changes is left of the middle, the pointer at the contrast button))
      w = Math.max(260, Math.min(this.width ?? Math.max(280, Math.min(340, (hi - lo) / 3)), hi - lo - 16));
      this.setVar("--chg-w", `${w}px`);
      left = Math.max(lo + 8, Math.min(hi - w - 8, this.heldRight !== null ? this.heldRight - w : r.left + r.width / 2 - w / 2));
      const top = r.bottom + 8;
      const bottom = Math.min(innerHeight, pane.bottom > top ? pane.bottom : innerHeight);
      this.setVar("--chg-h", `${Math.max(220, bottom - top - 8)}px`);
      this.el.style.left = `${left}px`;
      this.el.style.top = `${top}px`;
      at = laid();
      if (at.width && (Math.abs(at.left - left) > 0.5 || Math.abs(at.top - top) > 0.5)) {
        this.el.style.left = `${2 * left - at.left}px`;
        this.el.style.top = `${2 * top - at.top}px`;
      }
    }
    // (the pointer's middle at the button's: from the box as laid out, its borders in (w is its content's width:
    // the pointer sat 3.5 px off, the box's two borders and the pointer's own), its right inside the right border)
    const cs = getComputedStyle(this.el), ps = getComputedStyle(this.el, "::before");
    const half = (parseFloat(ps.width) + parseFloat(ps.borderLeftWidth) + parseFloat(ps.borderRightWidth)) / 2 || 5;
    const inner = left + (at.width || w) - parseFloat(cs.borderRightWidth || "0");
    this.setVar("--chg-arrow", `${Math.max(14, Math.min((at.width || w) - 24, inner - (r.left + r.width / 2) - half))}px`);
  }

  private key(e: KeyboardEvent): void {
    if (!this.open || e.defaultPrevented) return;
    const t = e.composedPath()[0] as HTMLElement | undefined;
    if (t?.closest?.("input:not([type=checkbox]):not([type=radio]), textarea, select, [contenteditable=true], .cm-editor")) return;
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const done = () => (e.preventDefault(), e.stopPropagation());
    if (e.key === "Escape") {
      // (a dialog of the panel's open over it, Settings or Keys: Esc is that dialog's)
      if (this.p.root.querySelector(".dialog:not([hidden])")) return;
      // (a person or a commit picked out in Blame's lists: let go first)
      if (this.mode === "blame" && this.blame?.unfocus()) return done();
      if (this.pick && this.graph?.aiming) (this.letGo(), this.refreshHint());
      else if (this.pick) (this.pick = null), this.render(), this.el.querySelector<HTMLElement>("#chg-from")?.focus();
      else this.off();
      done();
    } else if (this.mode === "diff" && (e.key === "]" || e.key === "[" || e.key === "n" || e.key === "N")) {
      this.step(e.key === "]" || e.key === "n" ? 1 : -1);
      done();
    } else if (this.mode === "diff" && (e.key === "d" || e.key === "D") && this.ran) {
      this.showPages(this.pages === "diff" ? "current" : "diff");
      done();
    }
  }

  // ---- the diff ----

  /** The changes the filters let through. */
  private shown(): ChangeItem[] {
    return this.items.filter((c) => this.kinds.has(c.kind));
  }

  private farKnown: { id: string; name: string } | null = null;
  private far: Promise<{ id: string; name: string } | null> | null = null;

  /** The host's newest tag, older than the graph has read (a quick choice at once; the picker asked for it). */
  private farTag(): Promise<{ id: string; name: string } | null> {
    this.far ??= (this.host.lastTag?.() ?? Promise.resolve(null))
      .then((t) => {
        if (t) this.labels.set(t.id, t.name);
        this.farKnown = t;
        if (this.open && this.pick) this.render();
        return t;
      })
      .catch(() => null);
    return this.far;
  }

  private ensureGraph(): Commits {
    if (this.graph) return this.graph;
    const holder = document.createElement("div");
    this.graph = new Commits(holder, {
      load: (skip, limit) => this.host.log(skip, limit),
      pick: (from, to, done) => this.choose({ from, to }, done),
      marked: () => this.renderHead(),
      color: (c) => this.host.color?.(c.author, c.email ?? "") ?? hashColor(c.email || c.author),
      tree: this.host.tree,
      words: this.host.words,
    });
    this.graph.onChange(() => {
      if (this.pair) this.graph!.mark(this.pair.from, this.pair.to);
      if (this.open) this.renderHead();
      if (this.open && this.pick) this.refreshQuick();
      // (no history, or the first page of it in: the list's empty state says which)
      else if (this.open && !this.ran && this.mode === "diff" && (this.graph!.failed || this.graph!.commits.length < 2)) this.render();
    });
    return this.graph;
  }

  /** The picker opened from From or To (the history read from here: asked for). */
  private openPicker(which: "from" | "to"): void {
    this.pick = this.pick === which ? null : which;
    const g = this.ensureGraph();
    if (this.pick) g.open(which);
    this.render();
    this.el.querySelector<HTMLElement>(".phx-commits .row[data-i], .qb, #chg-done")?.focus({ preventScroll: true });
  }

  /** A first end clicked let go (Esc, the popover closed): the list marks the pair compared again, nothing changed. */
  private letGo(): void {
    this.graph?.cancel();
    this.graph?.mark(this.pair?.from ?? null, this.pair?.to ?? null);
  }

  /** A pair chosen: the diff run; `done` closes the picker. */
  private choose(p: Pair, done: boolean): void {
    this.pair = p;
    this.graph?.mark(p.from, p.to);
    if (done) this.pick = null;
    this.flashFields();
    void this.run(p);
    this.render();
  }

  private turn = 0;

  private async run(p: Pair): Promise<void> {
    const r = this.host.diff;
    if (!r) return;
    const turn = ++this.turn;
    this.attrAbort?.abort();
    this.ran = p;
    this.items = [];
    this.cur = -1;
    this.error = "";
    this.busy = tr("changes.reading_two_versions");
    this.prog = undefined;
    this.pages = "diff";
    // (its pages in view once typeset, while the popover is open on Diff)
    this.diffShown = this.open && this.mode === "diff";
    r.show(this.diffShown);
    this.render();
    if (p.to !== null && p.from === p.to) {
      this.busy = "";
      return this.render();
    }
    try {
      const got = await r.start(
        p,
        this.look,
        this.hide,
        (busy, done, total) => {
          if (turn !== this.turn) return;
          this.busy = busy;
          this.prog = done !== undefined && total ? [done, total] : undefined;
          this.renderProg();
        },
        (changes) => {
          if (turn !== this.turn) return;
          this.setItems(changes);
        },
      );
      if (turn !== this.turn) return;
      this.busy = "";
      this.setItems(got);
      this.marks();
    } catch (e) {
      if (turn !== this.turn) return;
      this.busy = "";
      this.error = tr("changes.couldn_t_compare", { error: (e as Error).message ?? e });
      this.render();
    }
  }

  /** The diff's changes as the list's items, their authors filled in as the host knows them. */
  private setItems(changes: DiffChange[]): void {
    // (the card up kept while its change is the same one: the diff's states come again as it is typeset)
    const shown = this.delAt ? this.items[this.delAt.n - 1]?.was : undefined;
    // (the pages' marks asked again: a hover hit-tests the ones known till they come, a right-click waits for them)
    this.marksGen++;
    const old = new Map(this.items.map((i) => [`${i.file}:${i.old}:${i.neu}`, i]));
    this.items = changes.map((c, i) => {
      const it = itemOf(c, i + 1);
      const was = old.get(`${it.file}:${it.old}:${it.neu}`);
      if (was) (it.who = was.who), (it.wip = was.wip);
      return it;
    });
    this.cur = Math.min(this.cur, this.shown().length - 1);
    if (this.delAt && this.items[this.delAt.n - 1]?.was !== shown) this.marksStale();
    // (the pointer resting on the pages: what is under it now, the new marks asked for; every page's on the stage too)
    this.delRetest();
    this.marksAhead();
    this.render();
    const p = this.ran;
    if (p && this.host.attribute && this.items.length) {
      this.attrAbort?.abort();
      const a = (this.attrAbort = new AbortController());
      // (the list's rows filled in as their authors are known: only the list, the picker left as it is)
      void this.host.attribute(this.items, p, () => !a.signal.aborted && this.open && this.mode === "diff" && !this.pick && this.renderBody(), a.signal).catch(() => undefined);
    }
  }

  /** Change `d` steps on (‹ ›, ] [, N Shift+N): the diff's pages shown at it. */
  step(d: number): void {
    const v = this.shown();
    if (!v.length) return;
    this.cur = this.cur < 0 ? (d > 0 ? 0 : v.length - 1) : (this.cur + d + v.length) % v.length;
    this.pick = null;
    if (this.host.diff && this.ran) {
      if (this.pages !== "diff") this.showPages("diff");
      this.host.diff.goto(v[this.cur].k);
    }
    this.render();
    this.el.querySelector(".citem.cur")?.scrollIntoView({ block: "nearest", behavior: reduced() ? "auto" : "smooth" });
  }

  /** The diff's pages or the current version's (the diff kept). */
  private showPages(w: "diff" | "current"): void {
    this.pages = w;
    this.marks();
    this.render();
  }

  /** Ends the history does not list, named by the host ("What git has staged", "Proposal 3"). */
  private labels = new Map<string, string>();

  /** Diff `p` shown, the popover open (the host's own ask: a review's changes), its ends named by `names` where the history does not list them. */
  show(p: Pair, names: { from?: string; to?: string } = {}): void {
    if (names.from) this.labels.set(p.from, names.from);
    if (names.to && p.to) this.labels.set(p.to, names.to);
    this.mode = "diff";
    this.setOpen(true);
    this.choose(p, true);
    this.marks();
  }

  /** What `c` changed: Diff against its first parent (Blame's card). */
  diffCommit(c: BlameCommit | null): void {
    const g = this.ensureGraph();
    this.mode = "diff";
    const id = c ? (c.rev ?? c.id) : null;
    const at = id ? g.find(id) : -1;
    const parent = c && id ? (c.parent ?? (at >= 0 ? g.commits[at].parents[0] : undefined) ?? this.host.firstParentOf?.(id) ?? null) : null;
    this.save();
    this.setOpen(true);
    if (c && id && parent) {
      this.choose({ from: parent, to: id }, true);
      // (an older one than the graph has read: read on to it, the fields then naming both ends)
      if (at < 0)
        void (async () => {
          while (g.find(id) < 0 && g.hasMore && this.pair?.to === id) await g.load();
          this.renderHead();
        })();
    }
    this.marks();
    this.render();
  }

  /** The diff's colours on the list and the preview. */
  private applyColors(): void {
    const [a, d] = DIFF_COLORS[this.look.colors] ?? DIFF_COLORS.blue;
    this.el.style.setProperty("--chg-add", a);
    this.el.style.setProperty("--chg-del", d);
    for (const c of this.chips) c.style.setProperty("--chg-del", d);
  }

  /** The words of a version: its subject (a tag's name) and its short hash. */
  private name(id: string | null): { b: string; k: string } {
    if (id === null) return { b: this.host.tree?.title ?? tr("changes.working_tree"), k: tr("review.ago_now") };
    const g = this.graph;
    const i = g ? g.find(id) : -1;
    const c = i >= 0 ? g!.commits[i] : null;
    if (!c) return { b: this.labels.get(id) ?? id.slice(0, 12), k: this.labels.has(id) ? "" : "" };
    const tag = c.refs.find((r) => r.kind === "tag");
    const hashes = this.host.words?.hashes !== false;
    return { b: tag ? tag.name : c.subject, k: `${c.short} · ${agoWords(c.time, Date.now() / 1000)}${hashes ? "" : ` · ${c.author}`}` };
  }

  private flashFields(): void {
    if (reduced()) return;
    for (const f of this.el.querySelectorAll<HTMLElement>(".field")) {
      f.classList.remove("flash");
      void f.offsetWidth;
      f.classList.add("flash");
    }
  }

  // ---- drawing ----

  /** The count beside ± Changes: the diff's changes, once one is known (never read for it). */
  /**
   * The count beside ± Changes, one meaning per mode, said in the button's
   * title: Diff, the changes in the diff shown; Blame, the people who wrote
   * this version. Nothing to count (no diff run, Blame not worked out): no
   * number.
   */
  private badge(): void {
    let n = 0, says = "";
    if (this.mode === "diff") {
      n = this.ran && !this.busy ? this.shown().length : 0;
      says = tr("changes.n_changes_in_diff", { n });
    } else if (this.blameAsked && this.blame) {
      const s = this.blame.summary();
      n = s.waiting || s.busy ? 0 : s.people.filter((p) => p.key).length;
      says = tr("changes.n_people_wrote", { n });
    }
    for (const b of this.badges) {
      b.textContent = n > 0 ? String(n) : "";
      b.title = n > 0 ? says : "";
      if (n !== this.lastCount && n > 0 && !reduced()) {
        b.classList.remove("tick");
        void b.offsetWidth;
        b.classList.add("tick");
      }
    }
    const cmp = this.comparing && this.ran ? tr("changes.comparing_pages_show_diff", { from: this.name(this.ran.from).b, to: this.name(this.ran.to).b }) : "";
    for (const a of this.anchors) a.title = `${cmp}${n > 0 ? tr("changes.title_says", { title: CHANGES_TITLE, says }) : CHANGES_TITLE}`;
    this.lastCount = n;
    this.anchorState();
  }

  /** Whether a diff is on the pages (the popover open or not: closing it leaves the diff to be read). */
  get comparing(): boolean {
    return this.mode === "diff" && !!this.ran && this.pages === "diff";
  }

  /**
   * The ± Changes buttons' state: expanded while the popover is open;
   * pressed (on, active) while it is open or a diff is on the pages, so a
   * comparison left on with the popover closed is plain to see.
   */
  private anchorState(): void {
    const on = this.open || this.comparing;
    for (const a of this.anchors) {
      a.setAttribute("aria-expanded", String(this.open));
      a.setAttribute("aria-pressed", String(on));
      a.classList.toggle("on", on);
      a.classList.toggle("active", on);
      a.classList.toggle("chg-comparing", this.comparing);
    }
    // (the chip: while a diff, or Blame's colours, are on the pages and the popover is closed, from whatever path
    // they came or went; Blame's when Blame is the mode on the pages)
    const blame = this.mode === "blame" && this.blameAsked;
    const show = (blame || this.comparing) && !this.open;
    const kind = blame ? "blame" : "diff";
    const what = show && !blame ? this.shortRange() : "";
    for (const c of this.chips) {
      c.hidden = !show;
      if (!show) continue;
      c.dataset.kind = kind;
      c.setAttribute("aria-label", blame ? tr("changes.blame") : tr("changes.comparing"));
      const x = c.querySelector<HTMLElement>(".chg-chip-x")!;
      x.setAttribute("aria-label", blame ? tr("changes.stop_blame") : tr("changes.stop_comparing"));
      x.title = blame ? tr("changes.stop_blame_remove_its") : tr("changes.stop_comparing_show_current");
      const o = c.querySelector<HTMLElement>(".chg-chip-open")!;
      const key = `${kind}:${what}`;
      if (o.dataset.what !== key) {
        o.dataset.what = key;
        if (blame) (o.replaceChildren(html`<b>${tr("changes.blame")}</b>`), (o.title = tr("changes.blame_on_click_open")));
        else (o.replaceChildren(html`${tr("changes.comparing")} <b>${what}</b>`), (o.title = tr(this.ran?.to === null ? "changes.comparing_with_current_click" : "changes.comparing_click", { what })));
      }
    }
  }

  /** The diff's ends in a few letters, for the chip: the From version's short name (a tag, Overleaf's v8, git's short hash); a range "v5–v8". */
  private shortRange(): string {
    const p = this.ran;
    if (!p) return "";
    const short = (id: string) => {
      const g = this.graph;
      const i = g ? g.find(id) : -1;
      const c = i >= 0 ? g!.commits[i] : null;
      if (!c) return this.labels.get(id) ?? id.slice(0, 7);
      return c.refs.find((r) => r.kind === "tag")?.name ?? c.short;
    };
    return p.to === null ? short(p.from) : `${short(p.from)}–${short(p.to)}`;
  }

  render(): void {
    if (!this.open) return this.badge();
    if (this.hold.held(() => this.render())) return;
    const keep = this.el.querySelector(".body")?.scrollTop ?? 0;
    const focus = this.focusKey();
    const was = this.el.dataset.view;
    const view = `${this.mode}${this.pick ? "-pick" : ""}`;
    this.el.dataset.view = view;
    this.el.replaceChildren(html`<div class="grip" title="${tr("changes.drag_resize")}"></div>${this.head()}<div class="prog" hidden></div><div class="${`body${this.hide ? " hidedel" : ""}`}"></div>${this.foot()}`);
    this.renderProg();
    this.renderBody();
    const body = this.el.querySelector<HTMLElement>(".body")!;
    if (was === view) body.scrollTop = keep;
    this.wire();
    this.badge();
    this.refocus(focus);
  }

  /** The control the keyboard was on, by what it is (drawn again, the focus kept on its like). */
  private focusKey(): string | null {
    const a = (this.el.getRootNode() as ShadowRoot).activeElement as HTMLElement | null;
    if (!a || !this.el.contains(a)) return null;
    if (a.id) return `#${a.id}`;
    for (const k of ["m", "look", "i", "k", "col", "p", "c", "q", "reset", "skip"]) {
      const v = a.dataset[k];
      if (v !== undefined) return `[data-${k}="${CSS.escape(v)}"]${a.dataset.v !== undefined ? `[data-v="${CSS.escape(a.dataset.v)}"]` : ""}`;
    }
    return null;
  }

  private refocus(k: string | null): void {
    if (k) this.el.querySelector<HTMLElement>(k)?.focus({ preventScroll: true });
  }

  /** Just the head's fields (a first end clicked). */
  private renderHead(): void {
    if (!this.open) return;
    if (this.hold.held(() => this.render())) return;
    const ph = this.el.querySelector(".ph");
    if (!ph) return this.render();
    const focus = this.focusKey();
    ph.replaceWith(this.head());
    this.wire();
    this.refocus(focus);
  }

  private head(): DocumentFragment {
    const seg = html`<div class="seg" role="group" aria-label="${tr("changes.mode")}"><button type="button" data-m="diff" aria-pressed="${String(this.mode === "diff")}" disabled="${!this.host.diff}" title="${tr("changes.diff_see_what_changed")}">${tr("changes.diff")}</button><button type="button" data-m="blame" aria-pressed="${String(this.mode === "blame")}" disabled="${!this.blame}" title="${tr("changes.blame_see_who_last")}">${tr("changes.blame")}</button></div>`;
    const ttl = html`<div class="ttl"><h2>${tr("changes.changes")}</h2><span class="acts"><button type="button" class="ib2" id="chg-gear" aria-controls="chg-look" aria-expanded="${String(this.lookOpen)}" aria-label="${this.mode === "blame" ? tr("changes.blame_style") : tr("changes.diff_style")}" title="${this.mode === "blame" ? tr("changes.blame_style_colours_highlighting") : tr("changes.diff_style_colours_marks")}">⚙</button><button type="button" class="ib2" id="chg-x" aria-label="${tr("changes.close_changes")}" title="${tr("changes.close_esc")}">✕</button></span></div>`;
    let below: DocumentFragment;
    if (this.mode === "blame") below = html`<p class="sub">${tr("changes.who_last_changed_each")}</p>`;
    else {
      const p = this.pair;
      const f = p ? this.name(p.from) : null, t = this.name(p ? p.to : null);
      const field = (which: "from" | "to", n: { b: string; k: string } | null, clear: boolean) =>
        html`<div class="end"><span class="lab">${which === "from" ? tr("changes.from") : tr("changes.to")}</span><div class="${`field${this.pick === which ? " picking" : ""}`}" id="${`chg-${which}`}" tabindex="0" role="button" aria-expanded="${String(this.pick === which)}" aria-label="${`${which === "from" ? tr("changes.from") : tr("changes.to")}: ${n ? n.b : tr("changes.choose_version")}`}" title="${which === "from" ? tr("changes.older_version_click_choose") : tr("changes.newer_version_click_choose")}"><span class="tx">${n ? html`<b>${n.b}</b><code>${n.k || " "}</code>` : html`<b class="ph2">${tr("changes.choose")}</b><code>${tr("changes.version_from_history")}</code>`}</span>${clear ? html`<button type="button" class="clr" data-clr="${which}" aria-label="${which === "from" ? tr("changes.stop_comparing") : tr("changes.compare_with_working_tree")}" title="${which === "from" ? tr("changes.stop_comparing_show_current") : `Compare with ${this.host.tree?.title ?? tr("changes.working_tree_2")} instead`}">×</button>` : html`<span class="chev" aria-hidden="true">▾</span>`}</div></div>`;
      // (a diff chosen: how to stop it, in words, and its files to take away once it is made; never inside the look)
      // (their row there from the pair's choice on, the links disabled till the diff is made: the row coming and going
      // with the diff's run moved the list under it, a double-click's second click landing on the row below)
      const can = !!this.host.diff?.download && !!this.ran && !this.busy && !this.error;
      const off = !can, why = off ? tr("changes.available_once_diff_ready") : "";
      const dl = this.host.diff?.download ? html`<span class="dls"><span aria-hidden="true">⤓</span><button type="button" class="lnk" data-dl="pdf" disabled="${off}" title="${tr("changes.download_diff_s_pdf", { why })}">PDF</button><button type="button" class="lnk" data-dl="tex" disabled="${off}" title="${tr("changes.download_marked_up_source", { why })}">diff.tex</button></span>` : html``;
      const acts = p ? html`<div class="cmpacts"><button type="button" class="stop" id="chg-stop" title="${tr("changes.stop_comparing_show_current")}">${tr("changes.stop_comparing_2")}</button>${dl}</div>` : html``;
      below = html`<div class="ends">${field("from", f, !!p)}<span class="arrow" aria-hidden="true">→</span>${field("to", t, !!p?.to)}</div>${acts}`;
    }
    return html`<div class="ph">${ttl}${seg}${below}</div>`;
  }

  /** The progress line: the history's read, the diff's, the blame's; or an error with Try again. */
  private renderProg(): void {
    const el = this.el.querySelector<HTMLElement>(".prog");
    if (!el) return;
    let text = "", prog: [number, number] | undefined, err = "", again: (() => void) | null = null;
    const b = this.mode === "blame" && this.blameAsked ? this.blame?.summary() : null;
    if (b) {
      if (b.error) (err = b.error), (again = () => this.blame!.retry());
      else if (b.busy) {
        // (the history's own line while it is still being read; read to its end, what Blame does now: "Matching 25 files…")
        const h = this.histProgress, live = !!h && /history/i.test(h.text) && !(h.total && (h.done ?? 0) >= h.total);
        text = live ? h!.text : b.busy;
        prog = live && h!.total ? [h!.done ?? 0, h!.total] : b.progress;
      }
    } else if (this.mode === "diff") {
      if (this.error) (err = this.error), (again = () => this.ran && this.run(this.ran));
      else if (this.busy) (text = this.histProgress && /history/i.test(this.busy) ? this.histProgress.text : this.busy), (prog = this.prog ?? (this.histProgress?.total ? [this.histProgress.done ?? 0, this.histProgress.total] : undefined));
      else if (this.pick && this.histProgress) (text = this.histProgress.text), (prog = this.histProgress.total ? [this.histProgress.done ?? 0, this.histProgress.total] : undefined);
    }
    el.hidden = !text && !err;
    el.className = `prog${err ? " err" : ""}`;
    el.setAttribute("role", err ? "alert" : "status");
    if (err) {
      el.replaceChildren(html`<span>${err}</span><button type="button" class="again" title="${tr("changes.read_again")}">${tr("changes.try_again")}</button>`);
      el.querySelector<HTMLButtonElement>(".again")!.onclick = () => again?.();
      return;
    }
    if (!text) return el.replaceChildren();
    el.replaceChildren(html`<span>${text}</span><span class="${`track${prog ? "" : " ind"}`}" role="progressbar" aria-valuemin="0" aria-valuemax="${prog ? String(prog[1]) : null}" aria-valuenow="${prog ? String(prog[0]) : null}"><i style="${prog ? `width:${Math.min(100, (100 * prog[0]) / Math.max(1, prog[1]))}%` : null}"></i></span>`);
  }

  private renderBody(): void {
    const body = this.el.querySelector<HTMLElement>(".body");
    if (!body) return;
    if (this.hold.held(() => this.render())) return;
    // (where it was scrolled to, kept: the rows under the pointer stay)
    const keep = body.scrollTop;
    if (this.mode === "blame") body.replaceChildren(this.blameBody());
    else if (this.pick) {
      body.replaceChildren(this.pickerHead());
      const g = this.ensureGraph();
      body.append(g.element);
      g.render();
      if (!g.commits.length && g.hasMore && !g.busy) void g.load();
    } else body.replaceChildren(this.diffLook(), this.list());
    body.scrollTop = keep;
    // (⚙'s mark on the look drawn again, carried on where it was: a diff's answer drew the list
    // again a moment after ⚙ and the mark was gone)
    const look = body.querySelector<HTMLElement>("#chg-look"), since = performance.now() - this.lookMarked;
    if (look && since < LOOK_MARK_MS) (look.style.animationDelay = `${-Math.round(since)}ms`), look.classList.add("mark");
    this.wireBody();
    this.badge();
  }

  /** The footer: Diff's, always there (no jump as a diff comes): the pages shown, n of m, ‹ ›. */
  private foot(): DocumentFragment {
    if (this.mode !== "diff") return html``;
    const n = this.shown().length;
    const has = !!this.ran && !this.busy;
    const say = !this.ran ? tr("changes.no_diff_yet") : this.busy && !this.items.length ? "…" : this.cur < 0 ? tr("changes.n_changes", { n }) : tr("changes.change_at_of", { at: this.cur + 1, n });
    const pg = (w: "diff" | "current", l: string, t: string) => html`<button type="button" data-pg="${w}" aria-pressed="${String(this.pages === w)}" disabled="${!has}" title="${t}">${l}</button>`;
    return html`<div class="foot"><div class="seg tiny" role="group" aria-label="${tr("changes.pages_shown_d")}">${pg("diff", tr("changes.diff"), tr("changes.show_pages_with_changes"))}${pg("current", tr("changes.current"), tr("changes.show_current_version_keep"))}</div><span class="count" aria-live="polite">${say}</span><span class="r nav"><button type="button" id="chg-prev" aria-label="${tr("changes.previous_change")}" title="${tr("changes.previous_change_or_shift")}" disabled="${!n}">‹</button><button type="button" id="chg-next" aria-label="${tr("changes.next_change")}" title="${tr("changes.next_change_or_n")}" disabled="${!n}">›</button></span></div>`;
  }

  private pickerHead(): DocumentFragment {
    const w = this.pick!;
    const g = this.ensureGraph();
    const cs = g.commits;
    const word = this.host.words?.commit ?? "commit";
    const q: [string | null, string, string][] = [];
    if (w === "from") {
      const visit = this.host.lastVisit?.();
      if (visit && g.find(visit) >= 0) q.push([cs[g.find(visit)].id, tr("changes.your_last_visit"), tr("changes.version_from_when_you")]);
      const tag = cs.find((c) => c.refs.some((r) => r.kind === "tag"));
      const far = this.farKnown;
      if (!tag && !far) void this.farTag();
      const tagWord = word === "version" ? "label" : "tag";
      if (tag) q.push([tag.id, tr("changes.last", { tagWord, name: tag.refs.find((r) => r.kind === "tag")!.name }), tr("changes.compare_from_newest", { tagWord })]);
      else if (far) q.push([far.id, tr("changes.last", { tagWord, name: far.name }), tr("changes.compare_from_newest", { tagWord })]);
      const merge = cs.find((c) => c.parents.length > 1);
      if (merge) q.push([merge.parents[0], tr("changes.before_merge"), tr("changes.compare_from_just_before")]);
      if (cs[0] && !q.length) q.push([cs[0].id, word === "version" ? tr("changes.last_version") : tr("changes.last_commit_head"), tr("changes.compare_from_newest_2", { word })]);
    } else {
      q.push([null, this.host.tree?.title ?? tr("changes.working_tree"), tr("changes.compare_up_current_text")]);
      if (cs[0]) q.push([cs[0].id, word === "version" ? tr("changes.last_version") : tr("changes.last_commit_head"), tr("changes.compare_up_newest", { word })]);
    }
    const hint = g.aiming
      ? html`${tr("changes.compared_with_now")} <b>${tr("changes.click_another")}</b> ${tr("changes.pick_range_then_click")}`
      : html`${tr("changes.click_compare_with_current", { word })}`;
    const more = tr("changes.click_second_or_drag", { word });
    return html`<div class="pickhead"><b>${w === "from" ? tr("changes.compare_from") : tr("changes.up")}</b><button type="button" class="done" id="chg-done" title="${tr("changes.compare_selected_versions_esc")}">${tr("changes.done")}</button></div><div class="quick">${q.map(([h, l, t]) => html`<button type="button" class="qb" data-q="${h ?? ""}" title="${t}">${l}</button>`)}</div><div class="hint" id="chg-hint" title="${more}">${hint}</div>`;
  }

  /** A list's skeleton: rows shaped like the changes'. */
  private skeleton(n = 5): DocumentFragment {
    return html`${Array.from({ length: n }, (_, i) => html`<div class="skrow" aria-hidden="true"><span class="bone" style="width:70%"></span><span><span class="bone" style="${`width:${80 - ((i * 13) % 35)}%`}"></span><span class="bone" style="${`width:${40 - ((i * 7) % 15)}%`}"></span></span></div>`)}`;
  }

  private list(): DocumentFragment {
    const all = this.items;
    const n = this.shown().length;
    const word = this.host.words?.commit ?? "commit";
    const chips = KINDS.map((k) => {
      const m = all.filter((c) => c.kind === k).length;
      return m ? html`<button type="button" class="fchip" data-k="${k}" aria-pressed="${String(this.kinds.has(k))}" title="${this.kinds.has(k) ? tr("changes.hide_changes", { kind: kindWord(k).toLocaleLowerCase(locale()) }) : tr("changes.show_changes", { kind: kindWord(k).toLocaleLowerCase(locale()) })}">${kindWord(k)} <small>${m}</small></button>` : "";
    });
    const filters = all.length ? html`<div class="filters" role="group" aria-label="${tr("changes.kinds_change")}">${chips}<label class="toggle hd" title="${tr("changes.hide_deleted_text_list")}"><input type="checkbox" id="chg-hide" checked="${this.hide}"> ${tr("changes.hide_deletions")}</label></div>` : html``;
    if (!this.ran) {
      // (the history read at once, so a folder with none says so up front, not after "Choose a version…")
      const g = this.ensureGraph();
      if (!g.commits.length && g.hasMore && !g.busy) void g.load();
      if (g.failed && !g.commits.length) return html`<div class="empty"><b>${word === "version" ? tr("changes.no_history_here") : tr("changes.no_git_repository_here")}</b>${word === "version" ? g.failed : tr("changes.changes_compares_versions_from")}</div>`;
      if (!g.commits.length && !g.hasMore) return html`<div class="empty"><b>${tr("changes.no_history_yet")}</b>${word === "version" ? tr("changes.project_s_versions_will") : tr("changes.make_first_commit_later")}</div>`;
      return html`<div class="empty"><b>${tr("changes.pick_version_compare_with")}</b>${tr("changes.choose_starting_point", { word })}<button type="button" class="primary" id="chg-start" title="${tr("changes.open_history_choose_starting")}">${tr("changes.choose_version_2")}</button></div>`;
    }
    if (!all.length && this.busy) return this.skeleton();
    if (!all.length && this.error) return html``;
    if (!all.length) return html`<div class="empty"><b>${tr("changes.no_differences")}</b>${tr("changes.two_versions_have_same")}</div>`;
    if (!n) return html`${filters}<div class="empty"><b>${tr("changes.no_changes_match_these")}</b>${tr("changes.turn_one_filters_above")}</div>`;
    const groups = new Map<string, [ChangeItem, number][]>();
    this.shown().forEach((c, i) => (groups.get(c.sec) ?? groups.set(c.sec, []).get(c.sec)!).push([c, i]));
    const seen = this.seenItems;
    const fresh = seen.size > 0;
    const rows = [...groups].map(([s, arr]) => html`<div class="grp"><span>${s}</span><span>${arr.length}</span></div>${arr.map(([c, i]) => {
      const key = `${c.file}:${c.old}:${c.neu}`;
      const isNew = fresh && !seen.has(key);
      seen.add(key);
      const who = c.who;
      const col = who?.color ?? (who ? hashColor(who.name) : UNCOMMITTED);
      const mine = word === "version" ? tr("changes.not_saved_yet") : tr("changes.not_committed");
      const by = who ? html`<span class="av sm" style="${`background:${col}`}">${initials(who.name)}</span>${who.name}${who.time ? ` · ${agoWords(who.time, Date.now() / 1000)}` : ""}${who.short ? html` · <code>${who.short}</code>` : ""}${who.via ? html` · <span class="refp">${tr("changes.via_merge")}</span>` : ""}${c.wip ? tr("changes.plus_your_edits", { mine }) : ""}` : c.wip ? html`<span class="av sm" style="${`background:${UNCOMMITTED}`}">${tr("changes.you_initial")}</span>${tr("changes.you_mine", { mine })}` : html`<span>${c.file}</span>`;
      return html`<button type="button" class="${`citem${i === this.cur ? " cur" : ""}${isNew ? " new" : ""}`}" data-i="${i}" title="${tr("changes.show_this_change_on")}"><span class="k">${kindWord(c.kind)}</span><span class="w"><div>${c.old ? html`<del>${c.old}</del> ` : ""}${c.neu ? html`<ins>${c.neu}</ins>` : ""}</div><small>${by}</small></span></button>`;
    })}`);
    return html`${filters}<div class="rows">${rows}</div>`;
  }

  /** Blame's commits as seen (a skipped one's name and subject kept). */
  private seenCommits = new Map<string, BlameCommit>();

  private blameBody(): DocumentFragment {
    const b = this.blame;
    if (!b) return html`<div class="empty">${tr("changes.blame_needs_project_s")}</div>`;
    const L = b.look;
    const word = b.words.commit;
    const look = this.blameLook();
    if (!this.blameAsked)
      return html`${look}<div class="empty"><b>${tr("changes.see_who_wrote_each")}</b>${tr(L.color === "age" ? "changes.blame_intro_age" : "changes.blame_intro_author", { word })}<button type="button" class="primary" id="chg-blame-go" title="${tr("changes.read_history_colour_each")}">${tr("changes.show_who_wrote_what")}</button></div>`;
    const s = b.summary();
    if (!s.lines && (s.busy || s.waiting)) return html`${look}<div class="sec"><h3>${tr("changes.who_wrote_this_version")}</h3>${this.skeleton(3)}</div>`;
    if (!s.lines && s.error) return look;
    if (!s.lines) return html`${look}<div class="empty"><b>${tr("changes.no_pages_yet")}</b>${tr("changes.blame_colours_appear_once")}</div>`;
    const people = s.people.map((p) => html`<button type="button" class="${`prow${b.focusP === p.key ? " sel" : ""}`}" data-p="${p.key}" aria-pressed="${String(b.focusP === p.key)}" title="${b.focusP === p.key ? tr("changes.show_everyone_s_lines") : tr("changes.highlight_s_lines_on", { name: p.name })}"><span class="av" style="${`background:${p.color}`}">${p.key ? initials(p.name) : "Y"}</span><span class="nm"><span>${p.name}</span><span class="bar6"><i style="${`width:${Math.round((100 * p.n) / s.lines)}%;background:${p.color}`}"></i></span></span><span class="ct">${p.n}</span></button>`);
    // (the commits that own lines, and the ones skipped (they own none now), newest first: each with its Skip)
    const known = b.commitsKnown();
    for (const c of known) this.seenCommits.set(c.id, c);
    const hashes = b.words.hashes !== false;
    type Row = { time: number; row: DocumentFragment };
    const rows: Row[] = s.commits.map((c) => {
      const x = c.commit;
      const main = html`<button type="button" class="${`crow${b.focusC === c.c ? " sel" : ""}`}" data-c="${String(c.c)}" aria-pressed="${String(b.focusC === c.c)}" title="${b.focusC === c.c ? tr("changes.show_all_lines_again") : tr("changes.highlight_this_s_lines", { word })}"><span class="${`sw${x ? "" : " hatch"}`}" style="${`background:${c.color}`}"></span><span style="min-width:0"><div class="s">${x ? x.subject || tr("changes.no_subject") : word === "version" ? tr("changes.not_saved_history_yet") : tr("changes.not_committed_2")}</div><small>${x ? html`${x.author || x.email} · ${agoWords(x.time, Date.now() / 1000)}${hashes ? html` · <code>${x.short}</code>` : ""}${c.via ? html` · <span class="refp">${c.via.replace(/^On (\S+),.*/, "$1")}</span>` : ""}` : tr("changes.you_now")}</small></span><span class="ct">${c.n}</span></button>`;
      const skip = x ? html`<button type="button" class="skipb" data-skip="${x.id}" aria-pressed="false" title="${tr("changes.skip_this_for_example", { word })}">${tr("changes.skip")}</button>` : html``;
      return { time: x ? x.time : Infinity, row: html`<div class="crw">${main}${skip}</div>` };
    });
    for (const id of L.skip) {
      const x = this.seenCommits.get(id) ?? this.commitOf(id);
      const what = x ? x.subject || tr("changes.no_subject") : `${word === "version" ? tr("changes.version") : tr("changes.commit")} ${id.slice(0, 7)}`;
      rows.push({
        time: x ? x.time : -Infinity,
        row: html`<div class="crw skipped"><button type="button" class="crow" disabled title="${tr("changes.skipped_its_lines_are")}"><span class="sw" style="background:transparent"></span><span style="min-width:0"><div class="s">${what}</div><small>${x ? html`${x.author || x.email} · ${agoWords(x.time, Date.now() / 1000)}${hashes ? html` · <code>${x.short}</code>` : ""}` : ""}<span class="tag">skipped</span></small></span><span class="ct">–</span></button><button type="button" class="skipb" data-skip="${id}" aria-pressed="true" title="${tr("changes.skipped_click_include_this", { word })}">${tr("changes.skipped")}</button></div>`,
      });
    }
    rows.sort((a, b2) => b2.time - a.time);
    // (the count only once every file is in; till then the lists are said to be partial)
    const count = s.waiting ? tr("changes.so_far_files_read", { read: s.files - s.waiting, files: s.files }) : tr("changes.n_units", { n: s.lines, unit: s.unit });
    return html`${look}<div class="boff"><button type="button" class="stop" id="chg-blame-off" title="${tr("changes.stop_blame_remove_its")}">${tr("changes.stop_blame_2")}</button></div><div class="sec"><h3><span title="${s.unit === "words" ? tr("changes.counts_words_as_reader") : ""}">${tr("changes.who_wrote_version_count", { count })}</span></h3>${people}</div><div class="sec"><h3><span>${tr("changes.still_own_lines", { word })}</span></h3>${rows.map((r) => r.row)}</div>`;
  }

  /** A commit by its id, from the history read (a skipped one, kept from before, named). */
  private commitOf(id: string): BlameCommit | null {
    const g = this.graph;
    const i = g ? g.find(id) : -1;
    if (!g || i < 0) return null;
    const c = g.commits[i];
    return { id: c.id, short: c.short, author: c.author, email: c.email ?? "", time: c.time, subject: c.subject } as BlameCommit;
  }

  /** Blame's look, at the top of its list: Colour by, Style, Not committed; the rest in Settings. */
  private blameLook(): DocumentFragment {
    const L = this.blame!.look;
    const word = this.blame!.words.commit;
    const ramp = AGE_RAMPS[L.ages] ?? AGE_RAMPS.violet;
    return html`<div class="${`look${this.lookOpen ? "" : " folded"}`}" id="chg-look" role="group" aria-label="${tr("changes.blame_s_look")}">
      <div class="opt2"><span class="lab2">${tr("changes.colour_by")}</span>${this.segOf("color", L.color, [["author", tr("changes.author"), tr("changes.one_colour_per_person")], ["age", tr("changes.age"), tr("changes.newer_lines_are_stronger")]])}</div>
      ${L.color === "age" ? html`<div class="ramp">${tr("changes.newer")} ${ramp.light.map((c) => html`<i style="${`background:${c}`}"></i>`)} ${tr("changes.older")}</div>` : ""}
      <div class="opt2"><span class="lab2">${tr("changes.style")}</span>${this.segOf("style", L.style ?? "highlight", [["highlight", tr("changes.highlight"), tr("changes.soft_highlight_behind_text")], ["text", tr("changes.text"), tr("changes.colour_text_itself")], ["bar", tr("changes.bar"), tr("changes.bar_margin_next_each")]])}</div>
      <div class="opt2"><span class="lab2">${word === "version" ? tr("changes.not_saved_yet_2") : tr("changes.not_committed_2")}</span>${this.segOf("wip", L.wip, [["show", tr("changes.hatched"), tr("changes.grey_stripes")], ["hide", tr("changes.hide"), tr("changes.no_marking")]])}</div>
      <button type="button" class="lnk all" id="chg-all" title="${tr("changes.all_blame_settings_including")}">${tr("changes.all_settings")}</button></div>`;
  }

  /** Diff's look, at the top of its list: colours, added and deleted text; the rest in Settings. */
  private diffLook(): DocumentFragment {
    const L = this.look;
    return html`<div class="${`look${this.lookOpen ? "" : " folded"}`}" id="chg-look" role="group" aria-label="${tr("changes.diff_s_look")}">
      <div class="opt2"><span class="lab2">${tr("changes.colours")}</span><div class="swatches">${(Object.entries(DIFF_COLORS) as [ChangesDiffLook["colors"], [string, string, string]][]).map(([k, v]) => html`<button type="button" class="swb" data-look="colors" data-v="${k}" aria-pressed="${String(L.colors === k)}" title="${v[2]}" aria-label="${v[2]}"><i style="${`background:${v[0]}`}"></i><i style="${`background:${v[1]}`}"></i></button>`)}</div></div>
      <div class="opt2"><span class="lab2">${tr("changes.added")}</span>${this.segOf("ins", L.ins, [["wavy", tr("changes.wavy"), tr("changes.wavy_underline")], ["line", tr("changes.underline"), tr("changes.straight_underline")], ["mark", tr("changes.marker"), tr("changes.highlight_behind_text")], ["colour", tr("changes.colour"), tr("changes.colour_only")]])}</div>
      <div class="opt2"><span class="lab2">${tr("changes.deleted")}</span>${this.segOf("del", L.del, [["strike", tr("changes.struck"), tr("changes.struck_through")], ["mark", tr("changes.marker"), tr("changes.struck_through_highlighted")], ["caret", tr("changes.caret"), tr("changes.hide_deleted_text_show")]])}</div>
      <button type="button" class="lnk all" id="chg-all" title="${tr("changes.all_diff_settings_including")}">${tr("changes.all_settings")}</button></div>`;
  }

  private segOf<T extends string | number>(key: string, cur: T, opts: [T, string, string?][]): DocumentFragment {
    return html`<div class="seg small" role="group">${opts.map(([v, l, t]) => html`<button type="button" data-look="${key}" data-v="${String(v)}" aria-pressed="${String(cur === v)}" title="${t ?? null}">${l}</button>`)}</div>`;
  }

  /** The look changed, from the popover or the panel's Settings: kept, applied. */
  private setDiffLook(l: Partial<ChangesDiffLook>): void {
    this.look = { ...this.look, ...l };
    this.applyColors();
    if (this.ran) this.host.diff?.restyle(this.look, this.hide);
    this.save();
    this.render();
  }

  private setHide(v: boolean): void {
    this.hide = v;
    this.save();
    if (this.ran) this.host.diff?.restyle(this.look, this.hide);
    this.render();
  }

  private setBlameLook(l: Partial<BlameLook>): void {
    this.blame?.setLook(l);
    this.save();
    this.render();
  }

  /**
   * The panel's Settings, Changes: the same choices as the popover's look
   * sections (one place or the other, the same prefs), Diff's and Blame's
   * under a sub-heading each.
   */
  settingGroups(): { title: string; rows: SettingRowLike[] }[] {
    const groups: { title: string; rows: SettingRowLike[] }[] = [];
    const L = this.look;
    if (this.host.diff) {
      groups.push({ title: "Diff", rows: [
        { id: "chg-colors", label: tr("changes.diff_colours"), help: tr("changes.colours_for_added_deleted"), kind: "choice", options: Object.entries(DIFF_COLORS).map(([k, v]) => [k, v[2].replace(/ \(.*\)/, "")]), value: L.colors, set: (v) => this.setDiffLook({ colors: v as ChangesDiffLook["colors"] }) },
        { id: "chg-ins", label: tr("changes.diff_added_text"), kind: "choice", options: [["wavy", tr("changes.wavy")], ["line", tr("changes.underline")], ["mark", tr("changes.marker")], ["colour", tr("changes.colour")]], value: L.ins, set: (v) => this.setDiffLook({ ins: v as ChangesDiffLook["ins"] }) },
        { id: "chg-del", label: tr("changes.diff_deleted_text"), kind: "choice", options: [["strike", tr("changes.struck")], ["mark", tr("changes.marker")], ["caret", tr("changes.caret_only")]], value: L.del, set: (v) => this.setDiffLook({ del: v as ChangesDiffLook["del"] }) },
        { id: "chg-fig", label: tr("changes.diff_changed_figure"), kind: "choice", options: [["side", tr("changes.side_by_side")], ["over", tr("changes.overlay")], ["new", tr("changes.new_only")]], value: L.fig, set: (v) => this.setDiffLook({ fig: v as ChangesDiffLook["fig"] }) },
        { id: "chg-bars", label: tr("changes.diff_change_bars"), help: tr("changes.show_bar_next_each"), kind: "toggle", value: !!L.bars, set: (v) => this.setDiffLook({ bars: !!v }) },
        { id: "chg-hide", label: tr("changes.diff_hide_deletions"), help: tr("changes.hide_deleted_text_list"), kind: "toggle", value: this.hide, set: (v) => this.setHide(!!v) },
        { id: "chg-reset", label: tr("changes.diff_restore_default_style"), kind: "action", button: tr("changes.reset"), set: () => this.setDiffLook({ ...DIFF_LOOK }) },
      ] });
    }
    const b = this.blame;
    if (b) {
      const B = b.look;
      groups.push({ title: "Blame", rows: [
        { id: "bl-detail", label: tr("changes.blame_detail"), kind: "choice", options: [["line", tr("changes.line")], ["word", tr("changes.word")], ["char", tr("changes.character")]], value: B.detail, set: (v) => this.setBlameLook({ detail: v as BlameLook["detail"] }) },
        { id: "bl-color", label: tr("changes.blame_colour_lines_by"), kind: "choice", options: [["author", tr("changes.author")], ["age", tr("changes.age")]], value: B.color, set: (v) => this.setBlameLook({ color: v as BlameLook["color"] }) },
        { id: "bl-ws", label: tr("changes.blame_spacing_only_edits"), kind: "choice", options: [["ignore", tr("changes.ignore")], ["count", tr("changes.count")]], value: B.ws, set: (v) => this.setBlameLook({ ws: v as BlameLook["ws"] }) },
        { id: "bl-moved", label: tr("changes.blame_moved_text"), kind: "choice", options: [["keep", tr("changes.keep_its_writer")], ["mover", tr("changes.credit_mover")]], value: B.moved, set: (v) => this.setBlameLook({ moved: v as BlameLook["moved"] }) },
        { id: "bl-style", label: tr("changes.blame_style_2"), help: tr("changes.how_lines_are_coloured"), kind: "choice", options: [["highlight", tr("changes.highlight")], ["text", tr("changes.text")], ["bar", tr("changes.bar")]], value: B.style ?? "highlight", set: (v) => this.setBlameLook({ style: v as BlameLook["style"] }) },
        { id: "bl-wip", label: b.words.commit === "version" ? tr("changes.blame_not_saved_yet") : tr("changes.blame_not_committed"), kind: "choice", options: [["show", tr("changes.hatched")], ["hide", tr("changes.hide")]], value: B.wip, set: (v) => this.setBlameLook({ wip: v as BlameLook["wip"] }) },
        { id: "bl-since", label: tr("changes.blame_changed_since"), help: tr("changes.lines_older_than_this"), kind: "select", options: [["off", tr("changes.off")], ...b.summary().since.map((x) => [x.v, x.label] as [string, string]), ...(B.since !== "off" && !b.summary().since.some((x) => x.v === B.since) ? [[B.since, B.since.split(":").slice(1).join(":")] as [string, string]] : [])], value: B.since, set: (v) => this.setBlameLook({ since: String(v) }) },
        { id: "bl-bars", label: tr("changes.blame_bars"), help: tr("changes.only_for_bar_style"), kind: "choice", options: [["left", tr("changes.left_margin")], ["right", tr("changes.right_margin")]], value: B.bars, set: (v) => this.setBlameLook({ bars: v as BlameLook["bars"] }) },
        { id: "bl-width", label: tr("changes.blame_bar_width"), help: tr("changes.only_for_bar_style"), kind: "choice", options: [["2", tr("changes.thin")], ["4", tr("changes.medium")], ["7", tr("changes.wide")]], value: String(B.width), set: (v) => this.setBlameLook({ width: Number(v) }) },
        { id: "bl-people", label: tr("changes.blame_people_s_colours"), kind: "choice", options: [["okabe", tr("changes.okabe_ito")], ["overleaf", tr("changes.overleaf_s")]], value: B.people, set: (v) => this.setBlameLook({ people: v as BlameLook["people"] }) },
        { id: "bl-ages", label: tr("changes.blame_age_colours"), kind: "choice", options: (Object.entries(AGE_RAMPS) as [string, { name: string }][]).map(([k, v]) => [k, v.name] as [string, string]), value: B.ages, set: (v) => this.setBlameLook({ ages: v as BlameLook["ages"] }) },
        { id: "bl-reset", label: tr("changes.blame_restore_default_style"), help: tr("changes.skipped_commits_stay_skipped"), kind: "action", button: tr("changes.reset"), set: () => this.setBlameLook({ ...BLAME_LOOK, skip: b.look.skip }) },
      ] });
    }
    return groups;
  }

  private wire(): void {
    const $ = <T extends HTMLElement>(s: string) => this.el.querySelector<T>(s);
    $("#chg-x")!.onclick = () => this.off();
    // (⚙: to the look at the top of the list, marked a moment (its animation, once); from the picker, the list back first)
    // (the look folded away until ⚙ opens it: what is compared comes first, how it is drawn after)
    $("#chg-gear")!.onclick = () => {
      if (this.pick) (this.pick = null), this.letGo();
      this.lookOpen = !this.lookOpen;
      this.render();
      if (!this.lookOpen) return;
      const body = this.el.querySelector<HTMLElement>(".body"), look = this.el.querySelector<HTMLElement>("#chg-look");
      if (!body || !look) return;
      body.scrollTo({ top: 0, behavior: reduced() ? "auto" : "smooth" });
      this.lookMarked = performance.now();
      look.style.animationDelay = "";
      look.classList.remove("mark");
      void look.offsetWidth;
      look.classList.add("mark");
      look.querySelector<HTMLElement>("[aria-pressed=true]")?.focus({ preventScroll: true });
    };
    for (const b of this.el.querySelectorAll<HTMLButtonElement>(".ph [data-m]"))
      b.onclick = () => {
        const m = b.dataset.m as "diff" | "blame";
        // (Blame's half clicked: Blame asked for, worked out now; shown again: the history asked if it moved)
        if (m === "blame") (this.blameAsked = true), this.blame?.refreshHistory();
        if (this.mode === m && m !== "blame") return;
        this.mode = m;
        this.pick = null;
        this.cur = -1;
        this.save();
        this.marks();
        this.render();
      };
    const field = (which: "from" | "to") => {
      const f = $<HTMLElement>(`#chg-${which}`);
      if (!f) return;
      f.onclick = (e) => !(e.target as HTMLElement).closest(".clr") && this.openPicker(which);
      f.onkeydown = (e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), this.openPicker(which));
    };
    field("from");
    field("to");
    for (const b of this.el.querySelectorAll<HTMLButtonElement>("[data-clr]"))
      b.onclick = (e) => {
        e.stopPropagation();
        if (b.dataset.clr === "from") this.stopComparing();
        else if (this.pair) this.choose({ from: this.pair.from, to: null }, false);
      };
    const stop = $<HTMLButtonElement>("#chg-stop");
    if (stop) stop.onclick = () => this.stopComparing();
    for (const x of this.el.querySelectorAll<HTMLButtonElement>(".cmpacts [data-dl]")) x.onclick = () => this.host.diff?.download?.(x.dataset.dl as "pdf" | "tex");
    for (const b of this.el.querySelectorAll<HTMLButtonElement>("[data-pg]")) b.onclick = () => this.showPages(b.dataset.pg as "diff" | "current");
    const prev = $<HTMLButtonElement>("#chg-prev"), next = $<HTMLButtonElement>("#chg-next");
    if (prev) prev.onclick = () => this.step(-1);
    if (next) next.onclick = () => this.step(1);
    // (dragged wider or narrower from its left edge)
    const grip = $<HTMLElement>(".grip");
    if (grip)
      grip.onpointerdown = (e) => {
        grip.setPointerCapture(e.pointerId);
        const right = (this.heldRight = this.el.getBoundingClientRect().right);
        grip.onpointermove = (m) => {
          this.width = Math.max(300, Math.min(640, right - m.clientX));
          this.place();
        };
        grip.onpointerup = () => (grip.onpointermove = null);
      };
  }

  /**
   * Stop comparing: the diff ended, the pages back to the current version,
   * its marks and count cleared, and the popover back at "Pick a version".
   * Also the host's, where another view of the same pages takes the diff
   * over (Overleaf's detached PDF tab opened: its own Changes starts it).
   */
  stopComparing(): void {
    // (a diff still being made: its answers, when they come, are no one's)
    this.turn++;
    this.attrAbort?.abort();
    this.busy = "";
    this.prog = undefined;
    this.diffShown = false;
    this.pair = null;
    this.ran = null;
    this.items = [];
    this.cur = -1;
    this.error = "";
    this.pages = "diff";
    this.host.diff?.stop();
    this.marksStale();
    this.graph?.mark(null, null);
    this.marks();
    this.render();
  }

  /** The look's controls (the block at the top of the list) and the commits' Skip. */
  private wireLook(body: HTMLElement): void {
    const b = this.blame;
    for (const x of body.querySelectorAll<HTMLButtonElement>("#chg-look [data-look]"))
      x.onclick = () => {
        const k = x.dataset.look!, v = x.dataset.v!;
        if (this.mode === "blame") this.setBlameLook({ [k]: v } as Partial<BlameLook>);
        else this.setDiffLook({ [k]: v } as Partial<ChangesDiffLook>);
      };
    const all = body.querySelector<HTMLButtonElement>("#chg-all");
    if (all) {
      all.hidden = !this.p.settings;
      all.onclick = () => this.p.settings?.(this.mode === "blame" ? "Blame" : "Diff");
    }
    // (a commit skipped, or taken back: blamed again without it, kept)
    for (const x of body.querySelectorAll<HTMLButtonElement>(".skipb[data-skip]"))
      x.onclick = () => {
        if (!b) return;
        const id = x.dataset.skip!, skip = new Set(b.look.skip);
        if (skip.has(id)) skip.delete(id);
        else skip.add(id);
        this.setBlameLook({ skip: [...skip] });
      };
  }

  private wireBody(): void {
    const body = this.el.querySelector<HTMLElement>(".body");
    if (!body) return;
    const $ = <T extends HTMLElement>(s: string) => body.querySelector<T>(s);
    const done = $("#chg-done");
    if (done)
      done.onclick = () => {
        // (what the list shows is what is compared: a first end clicked, From it to the working tree;
        // Done closed the picker on it and compared nothing, From still "Choose…", "No diff yet")
        const g = this.graph, s = g?.shown;
        g?.cancel();
        this.pick = null;
        if (s?.from && (s.from !== this.pair?.from || s.to !== (this.pair?.to ?? null))) return this.choose({ from: s.from, to: s.to }, true);
        this.render();
        this.el.querySelector<HTMLElement>("#chg-from")?.focus();
      };
    const start = $("#chg-start");
    if (start) start.onclick = () => this.openPicker("from");
    const boff = $("#chg-blame-off");
    if (boff)
      boff.onclick = () => this.stopBlame();
    const go = $("#chg-blame-go");
    if (go)
      go.onclick = () => {
        this.blameAsked = true;
        this.marks();
        this.render();
      };
    for (const q of body.querySelectorAll<HTMLButtonElement>(".qb[data-q]"))
      q.onclick = () => {
        const h = q.dataset.q || null;
        const p = this.pair;
        const g = this.ensureGraph();
        if (this.pick === "from") {
          if (!h) return;
          const keepTo = p?.to && g.find(p.to) >= 0 && g.find(p.to) < g.find(h) ? p.to : null;
          this.choose({ from: h, to: keepTo }, true);
        } else {
          const from = p?.from ?? g.commits[1]?.id ?? g.commits[0]?.id;
          if (from) this.choose({ from: h === from ? (g.commits[g.find(from)]?.parents[0] ?? from) : from, to: h }, true);
        }
      };
    for (const c of body.querySelectorAll<HTMLButtonElement>(".fchip[data-k]"))
      c.onclick = () => {
        const k = c.dataset.k!;
        this.kinds.has(k) ? this.kinds.delete(k) : this.kinds.add(k);
        this.cur = -1;
        this.save();
        this.render();
      };
    const hide = $<HTMLInputElement>("#chg-hide");
    if (hide) hide.onchange = () => this.setHide(hide.checked);
    for (const c of body.querySelectorAll<HTMLButtonElement>(".citem"))
      c.onclick = () => {
        this.cur = Number(c.dataset.i);
        const it = this.shown()[this.cur];
        if (it && this.host.diff && this.ran) {
          if (this.pages !== "diff") this.showPages("diff");
          this.host.diff.goto(it.k);
        }
        this.render();
      };
    const b = this.blame;
    this.wireLook(body);
    for (const x of body.querySelectorAll<HTMLButtonElement>(".prow")) x.onclick = () => b?.focus("person", x.dataset.p ?? "");
    for (const x of body.querySelectorAll<HTMLButtonElement>(".crow")) x.onclick = () => b?.focus("commit", Number(x.dataset.c));
    // (the picker's hint follows a first end clicked)
    const g = this.graph;
    if (this.pick && g) g.element.onpointerup = () => setTimeout(() => this.open && this.pick && this.refreshHint(), 0);
  }

  /** The picker's quick choices, the history read further (a tag, a merge found): replaced where they changed, in place. */
  private refreshQuick(): void {
    const q = this.el.querySelector(".quick");
    const nq = this.pickerHead().querySelector(".quick");
    if (!q || !nq || q.textContent === nq.textContent) return;
    q.replaceWith(nq);
    this.wireBody();
  }

  private refreshHint(): void {
    const h = this.el.querySelector("#chg-hint");
    if (!h || !this.pick) return;
    const fresh = this.pickerHead();
    const nh = fresh.querySelector("#chg-hint");
    if (nh) h.replaceWith(nh);
    this.renderHead();
  }

  /** A merged commit's words for Blame's card ("On lina/related-work, merged into main (5d0a7e3)"), from the graph read so far. */
  via(id: string): string | null {
    const g = this.graph;
    if (!g?.commits.length) return null;
    const m = mergedVia(g.commits, id);
    if (!m) return null;
    const main = g.commits[0]?.refs.find((r) => r.kind === "branch")?.name ?? "main";
    return tr("changes.on_merged_into", { branch: m.branch, main, short: m.merge.short });
  }

  /** The graph read (Blame's merges need it): its first page; Blame asked for, so the history is being read anyway. */
  readHistory(): void {
    if (!this.blameAsked) return;
    const g = this.ensureGraph();
    if (!g.commits.length && g.hasMore && !g.busy) void g.load();
  }

  /** The history changed (a commit, a new version): read again, if it was read. */
  historyChanged(): void {
    if (!this.graph?.commits.length) return;
    void this.graph.reload();
  }

  // ---- the diff's marks on its pages: deleted text's card, the right-click menu ----

  /** Each page's marks, asked once a diff and again when its changes come again. */
  private pageMarks = new Map<number, PageMarks>();
  private marksGen = 0;
  private delCard: HTMLElement | null = null;
  /** The mark whose card is up (`pinned`: by a click, till Esc or a press outside). */
  private delAt: DiffMark | null = null;
  private delPinned = false;
  private delDwell: ReturnType<typeof setTimeout> | undefined;
  private delMove: { t: EventTarget | null; x: number; y: number } | null = null;
  private delFrame = 0;

  /** Whether deleted text is not shown on the diff's pages (Caret only, Hide deletions): its card offered there. */
  private get delHidden(): boolean {
    return this.comparing && (this.look.del === "caret" || this.hide);
  }

  /**
   * The marks of every page on the stage asked while the diff is on them:
   * when its changes come, when its pages are shown, when a page comes. A
   * right-click must be answered at once (the change's menu, else the
   * browser's), so they are known before a press can land on a page, never
   * asked first by the press itself (with the default look, which offers no
   * card on a move, a page's first right-click found none and fell through).
   */
  private marksAhead(): void {
    if (!this.comparing || !this.diffShown || !this.p.stage) return;
    for (const s of this.p.stage.querySelectorAll<HTMLElement>(".slot")) this.pageMarksOf(Number(s.dataset.k));
  }

  /** Page `k`'s marks entry, asked of the diff if it does not answer its changes yet (none known meanwhile: the last ones, else none). */
  private pageMarksOf(k: number): PageMarks | null {
    const marks = this.host.diff?.marks;
    if (!marks || !Number.isInteger(k) || k < 0) return null;
    const got = this.pageMarks.get(k);
    if (got && (got.gen === this.marksGen || got.asked)) return got;
    const gen = this.marksGen;
    const e: PageMarks = { gen: got?.gen ?? -1, ms: got?.ms ?? [], asked: true };
    this.pageMarks.set(k, e);
    // (come: the pointer's last place hit-tested again, as if it had moved: it may rest on a caret already)
    e.coming = Promise.resolve(marks(k)).then((m) => {
      if (this.pageMarks.get(k) !== e) return;
      this.pageMarks.set(k, { gen, ms: m, asked: false });
      // (the changes came again while these were made (an edit, a look): asked again at once, as they were
      // asked ahead, not left to the next press, which found these and fell through)
      if (gen !== this.marksGen) this.marksAhead();
      this.delRetest();
    }, () => void ((e.failed = true), this.pageMarks.get(k) === e && this.pageMarks.delete(k)));
    return e;
  }

  /**
   * Page `k`'s marks as they answer the changes now: asked if they do not,
   * and waited for, again while the changes come again meanwhile (the
   * answer landing for the changes before, asked once more); null: none to
   * ask (no diff), or the asking failed.
   */
  private async marksNow(k: number): Promise<DiffMark[] | null> {
    for (;;) {
      const e = this.pageMarksOf(k);
      if (!e || !this.comparing) return null;
      if (!e.asked && e.gen === this.marksGen) return e.ms;
      await e.coming;
      if (e.failed) return null;
    }
  }

  /** The pages' events for the diff's marks: a move hit-tests the marks known (once a frame, its page's box read in it: the pages refit, zoom and scroll), a right-click opens the menu. */
  private pagesWired(stage: HTMLElement): void {
    // (a press held for its page's marks (the contextmenu below) let go by what comes after it: another press, a key)
    let held: object | null = null;
    document.addEventListener("pointerdown", () => void (held = null), { capture: true });
    document.addEventListener("keydown", () => void (held = null), { capture: true });
    // (a page come on the stage (a build streaming its pages): its marks asked at once, as the others' were)
    if (typeof MutationObserver === "function")
      new MutationObserver((recs) => {
        if (recs.some((r) => [...r.addedNodes].some((n) => n instanceof Element && n.classList.contains("slot")))) this.marksAhead();
      }).observe(stage, { childList: true, subtree: true });
    stage.addEventListener("pointermove", (e) => {
      if (!this.delHidden || this.delPinned) return;
      this.delMove = { t: e.target, x: e.clientX, y: e.clientY };
      if (this.delFrame) return;
      this.delFrame = requestAnimationFrame(() => {
        this.delFrame = 0;
        const m = this.delMove;
        if (!m || !this.delHidden || this.delPinned) return;
        const at = this.markAt(m.t, m.x, m.y, true);
        if (at?.n === this.delAt?.n) return;
        this.delOver(at, m.x, m.y);
      });
    }, { passive: true });
    stage.addEventListener("pointerleave", (e) => {
      this.delMove = null;
      if (!this.delPinned && !(e.relatedTarget instanceof Node && this.delCard?.contains(e.relatedTarget))) this.delOver(null);
    });
    // (a click on a caret: its card pinned; elsewhere, a pinned card let go)
    // (the click at its press's place: a click's own is in whole pixels, a press's as the pointer was, the hover's)
    let press: [number, number] = [0, 0];
    stage.addEventListener("pointerdown", (e) => void (press = [e.clientX, e.clientY]), { passive: true });
    stage.addEventListener("click", (e) => {
      if (!this.delHidden) return;
      const [x, y] = Math.abs(press[0] - e.clientX) < 1 && Math.abs(press[1] - e.clientY) < 1 ? press : [e.clientX, e.clientY];
      const at = this.markAt(e.target, x, y, true);
      if (at) (this.delPinned = true), clearTimeout(this.delDwell), this.delShow(at, x, y);
      else if (this.delPinned) (this.delPinned = false), this.delOver(null);
    });
    document.addEventListener("pointerdown", (e) => {
      if (!this.delPinned || !this.delCard || e.composedPath().includes(this.delCard) || e.composedPath().includes(stage)) return;
      this.delPinned = false;
      this.delOver(null);
    }, { capture: true });
    // (Esc: the card first, the topmost thing open)
    document.addEventListener("keydown", (e) => {
      if (e.key !== "Escape" || !this.delCard || this.delCard.hidden) return;
      this.delPinned = false;
      this.delOver(null);
      e.stopPropagation();
      e.preventDefault();
    }, { capture: true });
    stage.addEventListener("contextmenu", (e) => {
      if (!this.comparing) return;
      const menu = (at: DiffMark) => {
        const it = this.items[at.n - 1];
        const items: MenuItem[] = [{ label: tr("changes.show_list"), act: () => this.showItem(at.n) }];
        if (this.host.diff?.source && it) items.push({ label: tr("changes.go_source"), act: () => this.host.diff?.source?.(at.n) });
        this.delOver(null);
        contextMenu(this.p.win, e.clientX, e.clientY, items, tr("changes.change", { n: at.n }));
      };
      held = null;
      const slot = (e.target as HTMLElement | null)?.closest?.<HTMLElement>(".slot");
      const k = Number(slot?.dataset.k);
      const got = slot ? this.pageMarksOf(k) : null;
      const at = got && !got.asked && got.gen === this.marksGen ? this.markAt(e.target, e.clientX, e.clientY, false) : null;
      if (at) return e.preventDefault(), menu(at);
      // (the page's marks not yet the changes' now (asked ahead, their answer still coming): the menu decided once
      // they are, the browser's held back meanwhile. Not the marks known till then: those of the changes before,
      // another layout (Hide deletions, a look, an edit typeset again) and other numbers, a press on the pages
      // drawn since found another change's box there, or none, the browser's menu then, and a press on a page
      // with none known yet waited only for an answer that could be the changes' before too)
      if (!got || (!got.asked && got.gen === this.marksGen)) return;
      e.preventDefault();
      const t = e.target, x = e.clientX, y = e.clientY;
      const press = (held = {});
      void this.marksNow(k).then((ms) => {
        // (another press, a key, since: this one let go)
        if (!ms || held !== press) return;
        held = null;
        const at = this.markAt(t, x, y, false);
        if (at) menu(at);
      });
    });
  }

  /** The change under a point of the pages: its deleted part (`del`; with Hide deletions, the change's box), else its box. Its page's marks asked the first time (none yet: null). */
  private markAt(target: EventTarget | null, cx: number, cy: number, del: boolean): DiffMark | null {
    // (an element the pages have redrawn since: what is there now)
    if (!(target as Node | null)?.isConnected) target = (this.p.win.getRootNode() as Document | ShadowRoot).elementFromPoint(cx, cy);
    const slot = (target as HTMLElement | null)?.closest?.<HTMLElement>(".slot");
    const stage = this.p.stage, size = this.p.pageSize?.();
    if (!slot || !stage || !size || !this.host.diff?.marks) return null;
    const got = this.pageMarksOf(Number(slot.dataset.k));
    if (!got) return null;
    const ms = got.ms;
    const r = slot.getBoundingClientRect();
    const x = ((cx - r.left) / r.width) * size.w, y = ((cy - r.top) / r.height) * size.h;
    // (a caret is a few points wide: 4 screen pixels round each mark, 2 points at least)
    const pad = Math.max(2, (4 * size.w) / r.width);
    for (const m of ms) {
      const it = this.items[m.n - 1];
      const b = del ? (m.del ?? (this.hide && it?.was ? m.box : undefined)) : m.box;
      if (!b || (del && !it?.was)) continue;
      if (x >= b[0] - pad && x <= b[2] + pad && y >= b[1] - pad && y <= b[3] + pad) return m;
    }
    return null;
  }

  /** The pointer resting on the pages hit-tested again (the marks changed, not it): the card changed only if another change is under it. */
  private delRetest(): void {
    const p = this.delMove;
    if (!p || !this.delHidden || this.delPinned) return;
    // (what is under it now: the pages drawn since may have put other elements there, and moved)
    p.t = null;
    const at = this.markAt(p.t, p.x, p.y, true);
    if (at?.n !== this.delAt?.n) this.delOver(at, p.x, p.y);
  }

  /** The mark under the pointer changed: its card after Blame's dwell (one up already follows at once), or none. */
  private delOver(at: DiffMark | null, x?: number, y?: number): void {
    this.delAt = at;
    clearTimeout(this.delDwell);
    if (!at) {
      if (this.delCard) this.delCard.hidden = true;
      return;
    }
    if (x === undefined || y === undefined) return;
    if (this.delCard && !this.delCard.hidden) this.delShow(at, x, y);
    else this.delDwell = setTimeout(() => this.delAt?.n === at.n && this.delShow(at, x, y), 180);
  }

  /** The card for change `at`'s deleted text, near the pointer: drawn once a change. */
  private delShow(at: DiffMark, px: number, py: number): void {
    const it = this.items[at.n - 1];
    if (!it?.was) return;
    if (!this.delCard) {
      const c = (this.delCard = document.createElement("div"));
      c.className = "blcard delcard";
      c.setAttribute("role", "tooltip");
      c.hidden = true;
      this.p.win.append(c);
      c.addEventListener("pointerleave", (e) => !this.delPinned && !(e.relatedTarget instanceof Node && this.p.stage?.contains(e.relatedTarget)) && this.delOver(null));
    }
    const c = this.delCard;
    if (c.dataset.n !== String(at.n) || c.hidden) {
      c.dataset.n = String(at.n);
      const [, d] = DIFF_COLORS[this.look.colors] ?? DIFF_COLORS.blue;
      c.style.setProperty("--chg-del", d);
      const long = it.was.split(" ").length >= 70;
      const p = this.ran;
      const range = p ? `${this.name(p.from).b} → ${this.name(p.to).b}` : "";
      c.replaceChildren(html`<div class="h">${tr("changes.deleted")}</div><div class="dtx">${it.was}${long ? " …" : ""}</div><div class="meta">${tr("changes.change_of", { n: at.n, total: this.items.length })}${range ? ` · ${range}` : ""}</div>`);
      c.hidden = false;
    }
    const W = c.offsetWidth || 300, H = c.offsetHeight || 80;
    const box = this.p.stage!.getBoundingClientRect();
    const x = Math.max(box.left + 6, Math.min(box.right - W - 6, px + 14));
    const y = py + H + 20 > box.bottom ? Math.max(box.top + 6, py - H - 12) : py + 16;
    c.style.left = `${x}px`;
    c.style.top = `${y}px`;
    const got = c.getBoundingClientRect();
    if (Math.abs(got.left - x) > 0.5 || Math.abs(got.top - y) > 0.5) (c.style.left = `${2 * x - got.left}px`), (c.style.top = `${2 * y - got.top}px`);
  }

  /** Change `n` shown in the list: the popover open on Diff, the change current, scrolled to. */
  private showItem(n: number): void {
    this.mode = "diff";
    this.pick = null;
    if (!this.kinds.has(this.items[n - 1]?.kind ?? "")) this.kinds = new Set(KINDS);
    this.cur = this.shown().findIndex((c) => c.k === n);
    this.setOpen(true);
    this.render();
    this.el.querySelector(".citem.cur")?.scrollIntoView({ block: "center" });
  }

  /** The diff gone or its changes other ones: its marks asked again when the pointer comes, the card and the menu put away. */
  private marksStale(): void {
    this.pageMarks.clear();
    this.delPinned = false;
    this.delOver(null);
    closeMenu();
  }
}

/** A row of the panel's Settings dialog (panel.ts SettingRow's shape, without importing the panel). */
export interface SettingRowLike {
  id: string;
  label: string;
  help?: string;
  kind: "toggle" | "choice" | "select" | "action";
  options?: [string, string][];
  value?: boolean | string;
  /** An action's button. */
  button?: string;
  set?(v?: boolean | string): void;
}
