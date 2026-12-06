// The preview panel: the pages, and around them controls that look native
// to the host (print.ts, viewer/STYLE.md). In Overleaf it fills the PDF pane
// under Overleaf's own toolbar (the extension puts its controls there); in
// VS Code and the watch it has its own bar: Rebuild and its menu, the
// build's status (its timing a click away), find, compare, download, the
// page, zoom, the problems, and a menu for the rest. Before the first page,
// the first page's sheet plays the opening (opening.ts) with the step under
// it; a package fetched later, a build running on, say so in the corner.
//
// Quality of life: floating (Overleaf's layout not found), drag by the
// header, resize from the corner, collapse (Alt+Shift+P); position, size
// and zoom remembered; a build that ships nothing keeps the last good page,
// crisp and usable, a strip saying why; problems jump to their line.

import type { CiteAnswer, PageImage, Status } from "./session.ts";
import { sentence } from "./words.ts";
import { KINDS, kindOf, plainDiagnostics, type Diagnostic, type Kind } from "./diagnostics.ts";
import type { PackageState } from "./packages.ts";
import { ENGINES, errorNeeds, type Engine } from "./engines.ts";
import { Viewer, type Cited } from "./viewer.ts";
import { VIEWER_CSS } from "./css.ts";
import { PRINT_CSS } from "./print.ts";
import { PROBLEMS_CSS, problemNode, type Problem } from "./problems.ts";
import { charOffset } from "./edits.ts";
import { html, rich } from "./html.ts";
import { OUTLINE_CSS, Outline, type Entry } from "./outline.ts";
import { KEYS, bindKeys, typing } from "./keys.ts";
import { zoomAnchor } from "./glide.ts";
import { REPORT_TO } from "./report.ts";
import type { Opening } from "./opening.ts";
import { LOOKS, lookFrom, lookOf, ready as lookReady, looksIn, play, preview as lookPreview, type OpeningLook } from "./openings/index.ts";
import { hintsFor, keyed } from "./hints.ts";
import { Calm, SheetLine, Tally, fetchedLine, type Fetched, type Said } from "./sheetline.ts";
import { WASP_PRESETS, stopsAt, waspColours, type WaspColours, type WaspLook } from "./wasp.ts";
import { REVIEW_CSS, Review, type ReviewHost } from "./review.ts";
import { BLAME_CSS, Blame, type BlameHost } from "./blame.ts";
import { CHANGES_BUTTON_CSS, Changes, DELETED_CSS, type ChangesHost, type ChangesPrefs } from "./changes.ts";
import { MENU_CSS, menuOpen } from "./ctxmenu.ts";
import { ScrollBars } from "./scrollbars.ts";
import type { PageSel } from "./sync.ts";
import { machineLine } from "./machine.ts";

import { AUTO, LANGS, LANG_NAMES, localize, tr, type Key, ltr } from "./i18n/index.ts";
/** What the status says while the engine makes the format (not cached: once per PhiTeX update). */
const MAKING = tr("panel.preparing_format_once_per");
/** A burst of packages after the first page ends once none is asked for in this long (ms): the next asked for as the last arrives is the same burst, its note kept up. */
const PKG_QUIET = 600;

/** The diff bar's state (Panel.diffBar). */
export interface DiffBar {
  /** The version compared against: "Submitted v1", or an update's files. */
  title: string;
  /** "3 h ago · Ammar". */
  when: string;
  changes: number;
  /** The change shown (1-based; 0: none yet). */
  at: number;
  showing: "diff" | "current";
  /** What it is doing, until it is done ("Fetching version 42…"). */
  busy?: string;
}
export type DiffBarActions = Partial<Record<"prev" | "next" | "toggle" | "pdf" | "tex" | "settings" | "close", () => void>>;

/** The diff's look, as diff.ts's DiffStyle (latexdiff's type and subtype, the colors). */
export interface DiffLook {
  markup: string;
  subtype: string;
  add_color: string;
  del_color: string;
}

/** What the panel shows, for controls that live outside it (a host's own toolbar). */
export interface ViewState {
  page: number;
  pages: number;
  zoom: string;
  debug: boolean;
  /** "ok" | "warning" | "error". */
  level: string;
  chip: string;
  chipTitle: string;
  /** The last repaint's keystroke→page time, and when it was (for a flourish). */
  speed?: { ms: number; at: number; first?: boolean };
  settings: boolean;
  /** Diagnostics: how many, and the worst severity (or ""). */
  diagCount: number;
  diagWorst: string;
  /** The zoom as a percentage (fit: what fitting the width comes to), as Overleaf's viewer shows it. */
  percent: number;
  /** The build's status as the bar says it: "Built", "· 42 ms", an error, a build running. */
  status: { text: string; more: string; err: boolean; busy: boolean };
  /** The timing popover's content: the last build's summary, its parts [what, how long], the last message. */
  timing: { summary: string; parts: [string, string][]; message: string };
}

/** A mark along the pages' scrollbar: a problem's place (`p`, its first box `box`) or a diff's change. */
type ScrollMark = { k: number; y: number; cls: string; title: string; go?: () => void; p?: { file: string; message: string; line: number | null; excerpt: Problem["excerpt"]; severity: "error" | "warning" }; box?: [number, number, number, number] };

/** What each kind of problem is, under its switch in Settings. */
const KIND_HELP: Record<Kind, string> = {
  error: tr("panel.latex_errors_files_not"),
  overfull: tr("panel.lines_that_stick_out"),
  underfull: tr("panel.lines_spread_too_far"),
  reference: tr("panel.undefined_references_citations"),
  font: tr("panel.missing_characters_substituted_fonts"),
  other: tr("panel.all_other_warnings"),
};

/** A row of the Settings dialog: the panel's own, or a host's (PanelEvents.settings). */
export interface SettingRow {
  id: string;
  label: string;
  /** A line under the label: what it does, where it is kept. */
  help?: string;
  /**
   * toggle: on or off; choice: a few buttons; select: a list; picks: any of
   * `options`, as tiles (`value` those picked, comma separated); action: a
   * button (`button` its label); info: `value` shown; swatches: one of
   * `options` as tiles; range: a slider from 0 to `max` (`value` its
   * number as text), set as it moves; colors: two
   * colour pickers (`value` "#rrggbb,#rrggbb"), set as they move; color:
   * one picker (`value` "#rrggbb"), set as it moves; custom:
   * `make`'s element under the help.
   */
  kind: "toggle" | "choice" | "select" | "picks" | "action" | "info" | "swatches" | "range" | "colors" | "color" | "custom";
  /** A swatches tile's picture drawn in its `art` (absent: Colour lines' own). */
  paint?(v: string, art: HTMLElement): void;
  /** A choice's or a list's values and labels. */
  options?: [value: string, label: string][];
  value?: boolean | string;
  button?: string;
  /** Why it can't be changed here: shown in its place, the row dimmed. */
  disabled?: string;
  /**
   * A swatches row's rows under one of its tiles (by the tile's value):
   * shown, compact, only while that tile is picked (Custom's pickers under
   * Custom). Their label and help are their pickers' names and tooltips.
   */
  under?: Record<string, SettingRow>;
  /** A colour row's reset: a small button beside the picker, shown while the colour is not `to` (as it came); `set` puts it back. */
  reset?: { to: string; help: string; set(): string | void };
  /** A picks tile's picture, played in `box` while the tile is on screen: stopped by what it returns. */
  tile?(v: string, box: HTMLElement): () => void;
  /** A range's top (its bottom 0; absent: 100). */
  max?: number;
  /** A custom row's element. */
  make?(): HTMLElement;
  /** It set (a toggle's on, a choice's value; an action: nothing): the host's error text if it could not. */
  set?(v?: boolean | string): Promise<string | void> | string | void;
}

/**
 * A group of the Settings dialog: a sub-heading (its title) and its rows,
 * in one of the dialog's sections (SECTIONS): `section`, else the one its
 * title is placed in, else General.
 */
export interface SettingsGroup {
  title: string;
  rows: SettingRow[];
  section?: string;
}

/**
 * The Settings dialog's sections, in order, and each one's sub-headings in
 * theirs (a host's other groups after them, in its order). View: how the
 * pages show, follow and jump. Colours: the pages' and the lines'. Build:
 * what is typeset and how, its packages, what it warns of. Changes: Diff's
 * and Blame's look. General: tips and updates, the host's own.
 */
const SECTIONS: [section: string, subs: string[]][] = [
  ["View", ["Preview", "Links", "Loading"]],
  ["Colours", ["Page colours", "Colour lines"]],
  ["Build", ["Project", "Builds", "Packages", "Warnings and errors"]],
  ["Changes", ["Diff", "Blame"]],
  ["General", ["Language", "Updates and tips"]],
];

/** A group's title from before the sections (a tab each), as its sub-heading now (Appearance's rows went to Loading and Page colours: its title opens Colours). */
const OLD_GROUPS: Record<string, string> = { Build: "Builds", "Warnings/Errors": "Warnings and errors", Appearance: "Page colours" };

/**
 * The words a section or sub-heading is shown in: its title (SECTIONS', a
 * host's, in English: what places it) in the person's language; a title
 * of no known group as it is (a host's own, already in their words).
 */
const GROUP_WORDS: Record<string, Key> = {
  View: "panel.group_view",
  Preview: "panel.group_preview",
  Links: "panel.group_links",
  Loading: "panel.group_loading",
  Colours: "panel.group_colours",
  "Page colours": "panel.group_page_colours",
  "Colour lines": "panel.group_colour_lines",
  Build: "panel.group_build",
  Project: "panel.group_project",
  Builds: "panel.group_builds",
  Packages: "panel.group_packages",
  "Warnings and errors": "panel.group_warnings_errors",
  Changes: "panel.group_changes",
  Diff: "panel.group_diff",
  Blame: "panel.group_blame",
  General: "panel.group_general",
  "Updates and tips": "panel.group_updates_tips",
  Language: "panel.group_language",
  Experimental: "panel.group_experimental",
  "Settings file": "panel.group_settings_file",
};
export function groupLabel(title: string): string {
  return GROUP_WORDS[title] ? tr(GROUP_WORDS[title]) : title;
}

/** The section a group's title (a sub-heading's, a section's own, or a tab's from before) is in; General for any other. */
export function settingsSection(title: string): string {
  const t = OLD_GROUPS[title] ?? title;
  return SECTIONS.find(([s, subs]) => s === t || subs.includes(t))?.[0] ?? "General";
}

/** The panel's own choices, kept by the host (PanelEvents.onPref, Panel.viewPrefs). */
export interface ViewPrefs {
  "dark-pdf": DarkPdf;
  opening: OpeningLook;
  underline: boolean;
}

export interface PanelEvents {
  /** Ctrl+click or a middle click on a link: the same viewer opened in a new tab at page `k`, `top` points down it (absent: such a click follows the link here). */
  onOpenAt?(k: number, top: number | null): void;
  /** What the citation under the pointer cites (Viewer's `cited`: its \cite's entries, from the source and the .bib). */
  onCited?(from: { k: number; x: number; y: number }, to: number, top: number | null): Cited[] | null;
  /** The page in view changed (the one an edit paints first). */
  onPage(p: number): void;
  /**
   * Page `k` is wanted: in view, not drawn at its current hash or zoom; a
   * promise settled once it is drawn (or not), so a page is asked for
   * once at a time (no promise: asked again whenever wanted).
   */
  onNeed?(k: number): void | Promise<void>;
  onPdf(): void;
  /** The debug check (a fresh build compared every 5 s): absent, no debug button. */
  onDebug?(on: boolean): void;
  onMain(m: string): void;
  onReload(): void;
  /** Clean rebuild: the project read again, typeset from the start. */
  onClean(): void;
  /** Rebuild with the files as they are (absent: onReload). Builds run by themselves on each edit; this is for when one is wanted anyway. */
  onRebuild?(): void;
  /** Compare with an earlier version (the host's picker, then the diff bar): absent, not offered. */
  onCompare?(): void;
  /** Clear the packages and formats kept (the host's cache): absent, not offered. */
  onClearCache?(): void;
  /** The boxes of [start, end) (bytes) of `file` on the pages (the session's placesOf): a problem's culprit, underlined; null while its place is not known (a page's origins not made yet). */
  onBoxes?(file: string, start: number, end: number): Promise<{ k: number; boxes: [number, number, number, number][] }[] | null>;
  /** The last build's log (the job's .log), or null: absent, no "View log". */
  onLog?(): Promise<string | null>;
  /** To `line` of `file` in the editor, at column `col` (1-based; absent: the line's start). */
  onGoto(file: string, line: number, col?: number): void;
  /** A double-click on page `k` at (x, y), PDF points from its top left: to the source. */
  onSyncSource?(k: number, x: number, y: number): void;
  /** The anonymized debug report (report.ts), for "Report a problem". */
  onReport?(): Promise<string>;
  /** The host's lines for the timing popover's "Copy debug info" (PhiTeX's version, the engine, where the files come from), first. */
  onDebugInfo?(): Promise<string[]>;
  /** Run this project with engine `e` from now on (the card's buttons). */
  onEngine?(e: Engine): void;
  /** The editor to `file`'s [from, to) (UTF-16 offsets); `focus` false keeps the focus on the page. */
  onGotoRange?(file: string, from: number, to: number, focus?: boolean): void;
  /** Text selected on the pages (boxes by page, PDF points): to its source. */
  onSelectPage?(sel: PageSel[]): void;
  /** Alt+Shift+P: return true if the host handled it (docked: PDF ⇄ PhiTeX); else the window collapses. */
  onShortcut?(): boolean;
  /** "Take the tour" (settings). */
  onTour?(): void;
  /** "What's new" (settings). */
  onNews?(): void;
  /**
   * The Language setting (General): the person's choice, "auto" or one of
   * i18n's LANGS, as the host keeps it, and keeping a new one (it applies
   * at the next load: the host reloads, or `help` says when). Absent: no
   * Language row.
   */
  language?: { value: string; help?: string; set(v: string): Promise<string | void> | string | void };
  /** The host's rows of the Settings dialog, by group: after the panel's own in a group of the same title. */
  settings?(): SettingsGroup[] | Promise<SettingsGroup[]>;
  /**
   * One of the panel's own choices (ViewPrefs) changed: the host keeps it
   * where its other settings are (the watch: the user's phitex.toml), and
   * says its error if it could not. The panel stores none; the host gives
   * them back with viewPrefs().
   */
  onPref?<K extends keyof ViewPrefs>(key: K, value: ViewPrefs[K]): Promise<string | void> | string | void;
  /** A project file's text as built (for Copy for an AI assistant: its lines around a problem, the main file's preamble), or null. */
  onSource(file: string): Promise<string | null>;
  /** The feature tips seen, every one so far: kept by the host where every port and browser reads them (the watch: the user's phitex.toml); absent, this browser's storage alone. */
  onTipsSeen?(ids: string[]): void;
  /** The contents beside the pages opened: the outline wanted now (the host's session's `outline()`). */
  onContents?(): void;
  /** A link to a web address on a page (absent: opened in a new tab). */
  onLink?(uri: string): void;
  /** Where `q` is on the pages (the host's MuPDF searches them all): absent, no find field. */
  onFind?(q: string): Promise<{ k: number; boxes: [number, number, number, number][] }[]>;
}

/**
 * What the panel says that depends on where it runs (the defaults:
 * Overleaf's; VS Code's webview gives its own). Text, but `about`: text with
 * <b> and <code> in it (html.ts's rich), or the host's own nodes (html``),
 * a link to the licence (#license) among them.
 */
export interface PanelWords {
  /** The header's badge, and its tooltip. */
  badge: string;
  badgeTitle: string;
  /** The line under the page, and what it opens. */
  byline: string;
  about: string | Node;
  /** The strip while the first build runs past 400 ms (`{s}`: the seconds so far); empty: no strip for builds at all (the host shows them). */
  preparing: string;
  /** Where the full license is. */
  license: string;
  /** Where the real PDF is, after a stop, an approximation or an engine not yet run. */
  realPdf: string;
  stopped: string;
  /** A sentence after "X isn't supported here yet": what to do instead (empty: nothing to add). */
  notReady: string;
  openFailed: string;
  /** The reading card's note, and where packages are kept. */
  reading: string;
  keptIn: string;
  /** The first page's three steps, as the sheet names them (reading, getting what it needs, building). */
  steps: [string, string, string];
}

const OVERLEAF_WORDS: PanelWords = {
  badge: tr("panel.unofficial_experimental"),
  badgeTitle: tr("panel.unofficial_extension_that_not"),
  byline: tr("panel.unofficial_phitex_extension_experimental"),
  // (made when a panel reads it, not when this module loads: nothing of the DOM before a page)
  get about() {
    // (the license link's place in the sentence: where {link} is)
    const [before, after] = tr("panel.about_foot", { link: "\u0000" }).split("\u0000");
    return html`${rich(tr("panel.about_overleaf"))}
      <div class="about-foot">${rich(before)}<a id="license" target="_blank" rel="noopener">${tr("panel.full_license")}</a>${rich(after ?? "")}</div>`;
  },
  preparing: tr("panel.getting_ready_for_instant"),
  license: "LICENSE.txt",
  realPdf: tr("panel.overleaf_s_own_pdf"),
  stopped: tr("panel.open_diagnostics_for_details"),
  notReady: tr("panel.use_overleaf_s_pdf"),
  openFailed: tr("panel.overleaf_s_own_pdf_2"),
  reading: tr("panel.your_project_s_files"),
  keptIn: tr("panel.this_browser"),
  steps: [tr("panel.reading_project"), tr("panel.fetching_packages"), tr("panel.typesetting")],
};

/** `c` if it is a #rrggbb color (what goes into a style or value attribute), else `or`. */
export function safeColor(c: unknown, or: string): string {
  return typeof c === "string" && /^#[0-9a-fA-F]{6}$/.test(c) ? c : or;
}

/** What a host may leave out: a control whose event it doesn't handle is hidden. */
export interface PanelOptions {
  words?: Partial<PanelWords>;
  /** Whose look (print.ts): Overleaf's (default), VS Code's (also found from its webview's body), or the watch's own. */
  host?: "overleaf" | "vscode" | "watch";
  /** One of the host's own files by its path (the license): its address (default: the path as it is). */
  fileUrl?(path: string): string;
  /** The document's contents beside the pages (outline.ts: the host gives them, `outline`), `t` or ☰ to show or hide. */
  outline?: boolean;
  /** The pages' keys (keys.ts: PDF viewers' and vim's, `?` lists them), and `e` for the problems; where the page owns the keyboard (the CLI's), not under an editor. */
  keys?: boolean;
  /** The feature tips shown by themselves on a first visit (default true; false: only What's new shows them, a demo's first visitors seeing no "New"). */
  tips?: boolean;
  /** Docked where the host has no toolbar of its own (the CLI's page, VS Code's webview): the panel's header and footer shown. */
  header?: boolean;
  /** The panel's footer (false: the host has its own status bar, the CLI's). */
  footer?: boolean;
  /** Notes on the pages and the agent's changes under review (review.ts): where the host keeps them (the watch). */
  review?: ReviewHost;
  /** Blame over the pages (blame.ts): the host's history (git, Overleaf's). */
  blame?: BlameHost;
  /** Changes (changes.ts): Diff and Blame as one popover under ± Changes; the host's history and diff. Absent with no blame: not offered. */
  changes?: ChangesHost;
  /** The ± Changes button is the host's own (Overleaf's toolbar: it calls changes.attach): none in the panel's bar. */
  ownChangesButton?: boolean;
}

/** Where the panel keeps its preferences (chrome.storage.local in the extension). */
export interface Prefs {
  load(): Promise<Partial<PanelPrefs>>;
  save(p: PanelPrefs): void;
}

export interface PanelPrefs {
  x: number | null;
  y: number | null;
  w: number;
  h: number;
  zoom: string;
  collapsed: boolean;
  details: boolean;
  /** Links: previewed on hover; Back and Forward after a jump; where a jump lands lit; Ctrl+click to a new tab. */
  peeks: boolean;
  backs: boolean;
  flashes: boolean;
  newTabs: boolean;
  /**
   * The reading aid (wasp.ts, Settings' Colour lines): each line of text
   * coloured by a gradient, alternating; its colours (a
   * preset, or Custom's two), how strong (0 to 200), which
   * text (the body's lines, or every line but display maths).
   */
  wasp: boolean;
  waspColours: WaspColours;
  waspCustom: [string, string];
  /** 0 to 200, 100 the default (wasp.ts's WaspLook / 100). */
  waspStrength: number;
  /** How much of a line fades, 0 to 200: 100 the whole line (the default); less, the colour only toward its end; more, held flat over more of it. */
  waspLength: number;
  waspText: "body" | "all";
  /** The highlight's scroll margin, % of the view's height (0 to 45): Viewer.margin. */
  margin: number;
  /**
   * The pages' colours (Settings' Page colours): as printed, a preset, or
   * Custom's page and text; drawn by a filter over what is drawn, never
   * the PDF's own (downloads stay the real PDF). Dark PDF, when on, wins.
   */
  pageColours: PageColours;
  pageCustom: [page: string, text: string];
  /** The marker's colour (where the editor's cursor is, a jump's place): "" the default amber. */
  markColour: string;
  /** The contents beside the pages, as the user last left them (shown or not); absent: shown, where there is room. */
  side?: boolean;
  /** Changes' mode and settings (changes.ts). */
  changes?: Partial<ChangesPrefs>;
}

/** The marker's own colour (an amber), as it came: markColour "" (the panel's CSS variables' own). */
const MARK = "#ffd600";

const DEFAULTS: PanelPrefs = { x: null, y: null, w: 440, h: 620, zoom: "fit", collapsed: false, details: false, peeks: true, backs: true, flashes: true, newTabs: true, wasp: false, waspColours: "classic", waspCustom: ["#1747d6", "#d0202a"], waspStrength: 100, waspLength: 100, waspText: "body", margin: 20, pageColours: "paper", pageCustom: ["#fbf6e9", "#2a2a2a"], markColour: "" };

/**
 * A page's CSS size at `cssWidth`: each side rounded up to whole device
 * pixels, as the core rounds a page's bitmap (crates/output/render:
 * `ceil` of its points times the scale), so a page drawn at the zoom
 * fills its box to the pixel. Rounded down, and the height made from the
 * rounded width, the box was up to three pixels short of the bitmap.
 */
export function pageBox(d: { w: number; h: number }, cssWidth: number, dpr = globalThis.devicePixelRatio || 1): [number, number] {
  const snap = (x: number) => Math.ceil(x * dpr) / dpr;
  return [snap(cssWidth), snap((d.h * cssWidth) / d.w)];
}


/** Material icons (Apache-2.0), inline: no dependency on the page's icon font. */
const PATHS: Record<string, string> = {
  preview: "M12 4.5C7 4.5 2.73 7.61 1 12c1.73 4.39 6 7.5 11 7.5s9.27-3.11 11-7.5c-1.73-4.39-6-7.5-11-7.5zM12 17c-2.76 0-5-2.24-5-5s2.24-5 5-5 5 2.24 5 5-2.24 5-5 5zm0-8c-1.66 0-3 1.34-3 3s1.34 3 3 3 3-1.34 3-3-1.34-3-3-3z",
  chevron_left: "M15.41 7.41 14 6l-6 6 6 6 1.41-1.41L10.83 12z",
  chevron_right: "M10 6 8.59 7.41 13.17 12l-4.58 4.59L10 18l6-6z",
  bug_report:
    "M20 8h-2.81c-.45-.78-1.07-1.45-1.82-1.96L17 4.41 15.59 3l-2.17 2.17C12.96 5.06 12.49 5 12 5s-.96.06-1.41.17L8.41 3 7 4.41l1.62 1.63C7.88 6.55 7.26 7.22 6.81 8H4v2h2.09c-.05.33-.09.66-.09 1v1H4v2h2v1c0 .34.04.67.09 1H4v2h2.81c1.04 1.79 2.97 3 5.19 3s4.15-1.21 5.19-3H20v-2h-2.09c.05-.33.09-.66.09-1v-1h2v-2h-2v-1c0-.34-.04-.67-.09-1H20V8zm-6 8h-4v-2h4v2zm0-4h-4v-2h4v2z",
  close_fullscreen: "M19 13H5v-2h14v2z",
  open_in_full: "M21 11V3h-8l3.29 3.29-10 10L3 13v8h8l-3.29-3.29 10-10z",
  sync: "M12 4V1L8 5l4 4V6c3.31 0 6 2.69 6 6 0 1.01-.25 1.97-.7 2.8l1.46 1.46C19.54 15.03 20 13.57 20 12c0-4.42-3.58-8-8-8zm0 14c-3.31 0-6-2.69-6-6 0-1.01.25-1.97.7-2.8L5.24 7.74C4.46 8.97 4 10.43 4 12c0 4.42 3.58 8 8 8v3l4-4-4-4v3z",
  download: "M5 20h14v-2H5v2zM19 9h-4V3H9v6H5l7 7 7-7z",
  error: "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-2h2v2zm0-4h-2V7h2v6z",
  warning: "M1 21h22L12 2 1 21zm12-3h-2v-2h2v2zm0-4h-2v-4h2v4z",
  info: "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-6h2v6zm0-8h-2V7h2v2z",
  refresh: "M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z",
  expand_more: "M16.59 8.59 12 13.17 7.41 8.59 6 10l6 6 6-6z",
  more_horiz: "M6 10c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm12 0c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm-6 0c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2z",
  search: "M15.5 14h-.79l-.28-.27A6.471 6.471 0 0 0 16 9.5 6.5 6.5 0 1 0 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z",
  compare: "M9.01 14H2v2h7.01v3L13 15l-3.99-4v3zm5.98-1v-3H22V8h-7.01V5L11 9l3.99 4z",
  history: "M13 3a9 9 0 0 0-9 9H1l3.89 3.89.07.14L9 12H6c0-3.87 3.13-7 7-7s7 3.13 7 7-3.13 7-7 7c-1.93 0-3.68-.79-4.94-2.06l-1.42 1.42A8.954 8.954 0 0 0 13 21a9 9 0 0 0 0-18zm-1 5v5l4.28 2.54.72-1.21-3.5-2.08V8H12z",
  copy: "M16 1H4c-1.1 0-2 .9-2 2v14h2V3h12V1zm3 4H8c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h11c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm0 16H8V7h11v14z",
  close: "M19 6.41 17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z",
  timer: "M15 1H9v2h6V1zm-4 13h2V8h-2v6zm8.03-6.61 1.42-1.42c-.43-.51-.9-.99-1.41-1.41l-1.42 1.42A8.96 8.96 0 0 0 12 4a9 9 0 1 0 9 9c0-2.12-.74-4.07-1.97-5.61zM12 20a7 7 0 1 1 0-14 7 7 0 0 1 0 14z",
  content_copy: "M16 1H4c-1.1 0-2 .9-2 2v14h2V3h12V1zm3 4H8c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h11c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm0 16H8V7h11v14z",
  log: "M14 2H6c-1.1 0-1.99.9-1.99 2L4 20c0 1.1.89 2 1.99 2H18c1.1 0 2-.9 2-2V8l-6-6zm2 16H8v-2h8v2zm0-4H8v-2h8v2zm-3-5V3.5L18.5 9H13z",
  toc: "M3 9h14V7H3v2zm0 4h14v-2H3v2zm0 4h14v-2H3v2zm16 0h2v-2h-2v2zm0-10v2h2V7h-2zm0 6h2v-2h-2v2z",
  dark: "M12 3a9 9 0 1 0 9 9c0-.46-.04-.92-.1-1.36a5.389 5.389 0 0 1-4.4 2.26 5.403 5.403 0 0 1-3.14-9.8c-.44-.06-.9-.1-1.36-.1z",
  keyboard: "M20 5H4c-1.1 0-1.99.9-1.99 2L2 17c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm-9 3h2v2h-2V8zm0 3h2v2h-2v-2zM8 8h2v2H8V8zm0 3h2v2H8v-2zm-1 2H5v-2h2v2zm0-3H5V8h2v2zm9 7H8v-2h8v2zm0-4h-2v-2h2v2zm0-3h-2V8h2v2zm3 3h-2v-2h2v2zm0-3h-2V8h2v2z",
  bolt: "M11 21h-1l1-7H7.5c-.58 0-.57-.32-.38-.66.19-.34.05-.08.07-.12C8.48 10.94 10.42 7.54 13 3h1l-1 7h3.5c.49 0 .56.33.47.51l-.07.15C12.96 17.55 11 21 11 21z",
  rate_review: "M20 2H4c-1.1 0-1.99.9-1.99 2L2 22l4-4h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zM6 14v-2.47l6.88-6.88c.2-.2.51-.2.71 0l1.77 1.77c.2.2.2.51 0 .71L8.47 14H6zm12 0h-7.5l2-2H18v2z",
  tips: "M9 21c0 .55.45 1 1 1h4c.55 0 1-.45 1-1v-1H9v1zm3-19C8.14 2 5 5.14 5 9c0 2.38 1.19 4.47 3 5.74V17c0 .55.45 1 1 1h6c.55 0 1-.45 1-1v-2.26c1.81-1.27 3-3.36 3-5.74 0-3.86-3.14-7-7-7z",
};
/** A problem's Copy for an AI assistant button (`i`: its row's place in the list). */
const copyBtn = (i: number) =>
  html`<button type="button" class="copyai" data-i="${i}" title="${tr("panel.copy_this_problem_for")}" aria-label="${tr("panel.copy_for_ai_assistant")}">${icon("copy", 16)}</button>`;

/** An icon by name (PATHS), as an <svg>. */
const icon = (name: string, size = 18) =>
  html`<svg class="icon" viewBox="0 0 24 24" width="${size}" height="${size}" aria-hidden="true"><path fill="currentColor" d="${PATHS[name]}"/></svg>`.firstElementChild!;

/** The zoom panel prefs keep: "fit", "page", or a scale from 0.25 to 8 as a string. Anything else
 * (NaN, Infinity, a number out of range, a word no menu has) is "fit": a zoom that is not a
 * number made every page's scale NaN, the pages stretched bitmaps and every zoom NaN again, kept
 * with the prefs from one load to the next. */
/**
 * A zoom gesture's factor `f` a frame later, `dt` ms on, toward `goal`: in log terms (a
 * zoom in and out at the same pace), most of the way in 200 ms; there once within 0.1% (0.3% was a step of 4 px at the end, a page 1,300 px wide).
 */
export function zoomToward(f: number, goal: number, dt: number): number {
  if (!(f > 0) || !Number.isFinite(f)) return goal;
  const k = 1 - Math.exp(-Math.max(0, Number.isFinite(dt) ? dt : 16) / 90);
  return Math.abs(goal - f) / goal < 0.001 ? goal : f * Math.pow(goal / f, k);
}

export function zoomOf(z: unknown): string {
  if (z === "fit" || z === "page") return z;
  const n = typeof z === "number" ? z : typeof z === "string" && z.trim() ? Number(z) : NaN;
  return Number.isFinite(n) ? String(Math.min(8, Math.max(0.25, n))) : "fit";
}

/** A problem told as a message and a place (no card from the build): as a card, its detail its note. */
function asProblem(d: Diagnostic): Problem {
  return { severity: d.severity === "info" ? "note" : d.severity, code: "", message: d.message, notes: d.detail ? [d.detail] : [], help: [], suggestions: [], file: d.file ?? null, line: d.line ?? null, col: null, excerpt: null, context: [], included: [], box: null };
}

/** The zooms the menu offers: fit the width, the whole page, then percentages. */
const ZOOMS: [string, string][] = [["fit", tr("panel.page_width")], ["page", tr("panel.fit_page")], ["0.5", "50%"], ["0.75", "75%"], ["1", "100%"], ["1.25", "125%"], ["1.5", "150%"], ["2", "200%"], ["3", "300%"]];

/** A page's lines in a tip's demo, as wide as given (%). */
/** Bytes fetched so far, as the sheet says them (" · 3.8 MB"; nothing before any). */

/** A duration as it reads best: 0.7 ms, 42 ms, 2.6 s, 14 s. */
const dur = (ms: number) => ltr(ms < 10 ? `${ms.toFixed(1)} ms` : ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(ms < 10000 ? 1 : 0)} s`);

/** A time's parts as the popover draws them: a bar of them, and their names and times under it (`cycle`: colours used again past it). */
const bars = (parts: [string, number][], cycle = Infinity) =>
  html`<div class="tbar">${parts.map(([, ms], i) => html`<i class="c${i % cycle}" style="flex-grow:${Math.max(ms, 0.05)}"></i>`)}</div><div class="legend">${parts.map(([n, ms], i) => html`<span><i class="c${i % cycle}"></i>${n} ${dur(ms)}</span>`)}</div>`;

/** The timing popover's row for the last page drawn as strips (Strips' `data-frame`): its time, split, and its strips drawn and reused. */
function framePart(json: string | undefined): DocumentFragment | "" {
  if (!json) return "";
  const f = JSON.parse(json) as { page: number; inView: boolean; drawn: number; kept: number; probe: number; draw: number; watch: number; request: number; decode: number };
  const split: [string, number][] = [[tr("panel.finding_what_changed"), f.probe], [tr("panel.drawing"), f.draw], [tr("panel.waiting_for_engine"), Math.max(0, f.request - f.watch)], [tr("panel.decoding"), f.decode]];
  return html`<div class="row"><span class="k">${tr(f.inView ? "panel.drawing_page_in_view" : "panel.drawing_page", { page: f.page })}</span><span class="v">${dur(f.request + f.decode)}</span>${bars(split)}<span class="note">${tr("panel.drew_slices_reused", { n: f.drawn, kept: f.kept })}</span></div>`;
}

/** The last page drawn (Strips' `data-frame`) in words, for Copy debug info: framePart's numbers as a line. */
function frameText(json: string): string {
  const f = JSON.parse(json) as { page: number; inView: boolean; drawn: number; kept: number; probe: number; draw: number; watch: number; request: number; decode: number };
  return (
    `page ${f.page}${f.inView ? " (in view)" : ""} in ${dur(f.request + f.decode)}: finding what changed ${dur(f.probe)}, drawing ${dur(f.draw)}, ` +
    `waiting for the engine ${dur(Math.max(0, f.request - f.watch))}, decoding ${dur(f.decode)}; ${f.drawn} slices drawn, ${f.kept} kept`
  );
}

/** The session's names for a build's parts, as the popover says them. */
const PART_NAMES: Record<string, string> = {
  "first paint": tr("panel.typesetting_this_page"),
  "fixed point": tr("panel.typesetting_every_page"),
  "keystroke→page": tr("panel.keystroke_page"),
  rebuilt: tr("panel.parts_redone"),
  batching: tr("panel.edits_batched"),
};

/** What each of those says, for a writer (the session's own parenthesis is for PhiTeX's developers: the debug report has it). */
const PART_NOTES: Record<string, string> = {
  "first paint": tr("panel.time_spent_engine"),
  "fixed point": tr("panel.whole_document_including_references"),
  rebuilt: "",
  batching: "",
};

/** The session's names for a sum's parts ("queued 1.4 + round trip 1.0 + paint 0.7"), as the popover says them. */
const SPLIT_NAMES: Record<string, string> = {
  queued: tr("panel.split_waiting"),
  "round trip": tr("panel.split_engine"),
  paint: tr("panel.drawing"),
  "build and paint": tr("panel.split_building_drawing"),
};

/**
 * One of the session's timing lines ("first paint  7847.00 ms (in the core: …)",
 * "keystroke→page  2.7 ms = queued 1.4 + round trip 1.0 + paint 0.7"): its
 * label, its value said evenly, the sum's parts (a bar), the parenthesis a note.
 */
function part(key: string, raw: string): { key: string; label: string; value: string; ms?: number; split?: [string, number][]; note?: string } {
  const label = PART_NAMES[key] ?? key.charAt(0).toUpperCase() + key.slice(1);
  const paren = /\s*\(([^)]*)\)\s*$/.exec(raw);
  let rest = paren ? raw.slice(0, paren.index) : raw;
  const note = paren?.[1];
  const num = /^([\d.]+)\s*(ms|s)\b\s*/.exec(rest);
  if (!num) return { key, label, value: rest.trim(), note };
  const ms = Number(num[1]) * (num[2] === "s" ? 1000 : 1);
  rest = rest.slice(num[0].length).trim();
  let split: [string, number][] | undefined;
  if (rest.startsWith("=")) {
    split = [...rest.slice(1).matchAll(/([a-z][a-z ]*?)\s+([\d.]+)/gi)].map((m): [string, number] => [SPLIT_NAMES[m[1].trim()] ?? m[1].trim(), Number(m[2])]);
    rest = "";
  }
  const extra = rest.replace(/^·\s*/, "");
  return { key, label, value: dur(ms), ms, split, note: [key in PART_NOTES ? PART_NOTES[key] : note, extra].filter(Boolean).join(" · ") || undefined };
}

const lines = (...w: number[]) => w.map((x) => html`<i style="width:${x}%"></i>`);

/**
 * Feature tips, each shown once (own-bar hosts): the control it points at,
 * its words, new or not, and a small looping demo of it (CSS only: .tip .demo
 * in print.ts; still, at its end state, with reduced motion).
 */
const TIPS: { id: string; at: string; title: string; text: string; demo: () => DocumentFragment; fresh?: boolean }[] = [
  {
    id: "live", at: "#st", title: tr("panel.typeset_as_you_type"),
    text: tr("panel.no_need_compile_pages"),
    // (a heading typed in the editor, the page's heading following it letter by letter, the time it took)
    demo: () => html`<div class="demo live" aria-hidden="true"><div class="ed"><span class="k">\\section{</span><span class="ty">${tr("panel.results")}</span><span class="car"></span><span class="k">}</span><i style="width:80%"></i><i style="width:60%"></i></div><div class="pg"><b>1&nbsp;&nbsp;<span class="ty">${tr("panel.results")}</span></b>${lines(95, 90, 70)}</div><span class="ms">${icon("bolt", 11)}12 ms</span></div>`,
  },
  {
    id: "changes", at: "#b-changes", title: tr("panel.changes"), fresh: true,
    text: tr("panel.click_changes_see_what"),
    // (a sentence changes, then the change marked, then the navigator; Overleaf's compare tip had it first)
    demo: () => html`<div class="demo cmp" aria-hidden="true">${tr("panel.results_are")} <span class="del">${tr("panel.good")}</span><span class="add">${tr("panel.excellent")}</span>.<span class="ver"><i class="v0">${tr("panel.submitted_v1")}</i><i class="v1">${tr("panel.now_vs_submitted_v1")}</i></span><span class="tag">‹ 1 / 1 ›</span></div>`,
  },
  {
    id: "rebuild", at: "#b-rec", title: tr("panel.clean_rebuild"),
    text: tr("panel.phitex_builds_automatically_as"),
    demo: () => html`<div class="demo reb" aria-hidden="true"><div class="mbar"><span class="msplit"><span class="go">${icon("refresh", 12)}${tr("panel.rebuild")}</span><span class="dd">${icon("expand_more", 12)}</span></span></div><div class="mmenu"><span>${tr("panel.rebuild")}</span><span class="pick">${tr("panel.clean_rebuild")}</span></div><div class="pg">${lines(60, 95, 90, 70, 92, 50)}</div></div>`,
  },
  {
    id: "more", at: "#b-more", title: tr("panel.dark_pdf_more"),
    text: tr("panel.dark_pdf_log_table"),
    demo: () => html`<div class="demo drk" aria-hidden="true"><div class="mbar"><span class="dots">${icon("more_horiz", 14)}</span></div><div class="mmenu"><span class="pick">${icon("dark", 11)}${tr("panel.dark_pdf")}<b>✓</b></span><span>${tr("panel.view_log")}</span></div><div class="pg">${lines(55, 95, 88, 92, 60, 85)}</div></div>`,
  },
  {
    id: "contents", at: "#b-side", title: tr("panel.contents"), fresh: true,
    text: tr("panel.shows_document_s_sections"),
    demo: () => html`<div class="demo toc" aria-hidden="true"><div class="col"><span>${tr("panel.1_introduction")}</span><span>${tr("panel.2_method")}</span><span>${tr("panel.3_results")}</span><i class="at"></i></div><div class="pg"><div class="roll">${lines(45, 95, 90, 70)}<s></s>${lines(40, 92, 85, 60)}<s></s>${lines(42, 90, 94, 75)}</div></div></div>`,
  },
];

export class Panel {
  private root: ShadowRoot;
  private host: HTMLElement;
  private docked: HTMLElement | null = null;
  private win: HTMLElement;
  private prefs: PanelPrefs = { ...DEFAULTS };
  private store?: Prefs;
  private at = 0;
  private last: PageImage | null = null;
  /** A page drawn in this page's life: the engine is up, a rebuild's opening starts past loading it. */
  private drewOnce = false;
  /**
   * The step an opening says first: the one now, else loading the engine, or, once it ran here, typesetting.
   * (Packages fetched say their own step as they come, `packages`: a rebuild's opening said "Fetching packages"
   * before any was asked for, in a watch with TeX Live's files too, which fetches none.)
   */
  private firstStep(): string {
    return this.stepNow || this.words.steps[this.drewOnce ? 2 : 0];
  }
  private url: string | null = null;
  private lastStatus: Status | null = null;
  private listeners: ((s: ViewState) => void)[] = [];
  private speed?: { ms: number; at: number; first?: boolean };
  private debugOn = false;
  private ev!: PanelEvents;
  private ownChanges = false;
  /** A page that came while text in the shown one was selected: shown once the selection ends. */
  private viewer!: Viewer;
  /** The host's look, and whether the panel has a bar of its own (VS Code, the watch, floating). */
  private kind: "overleaf" | "vscode" | "watch";
  private ownBar: boolean;

  private $ = <T extends HTMLElement = HTMLElement>(sel: string) => this.root.querySelector(sel) as T;

  private words: PanelWords;

  constructor(ev: PanelEvents, store?: Prefs, opts: PanelOptions = {}) {
    this.store = store;
    this.ev = ev;
    const w = (this.words = { ...OVERLEAF_WORDS, ...opts.words });
    const vscode = /\bvscode-/.test(document.body?.className ?? "");
    this.kind = opts.host ?? (vscode ? "vscode" : "overleaf");
    this.ownBar = !!opts.header;
    // (the panel in the person's language and its direction: Arabic's right to left; the pages' stage stays left to right)
    const host = localize(document.createElement("phitex-preview"));
    this.root = host.attachShadow({ mode: "open" });
    const item = (id: string, name: string, label: string, sub = "", cls = "") =>
      html`<button type="button" role="menuitem" id="${id}" class="${cls || null}">${name ? html`<span class="icon">${name}</span>` : html`<span class="check"></span>`}<span>${label}</span>${sub ? html`<span class="sub">${sub}</span>` : ""}</button>`;
    const style = document.createElement("style");
    style.textContent = VIEWER_CSS + PROBLEMS_CSS + OUTLINE_CSS + PRINT_CSS + (opts.review ? REVIEW_CSS : "") + (opts.blame || opts.changes ? BLAME_CSS + CHANGES_BUTTON_CSS + DELETED_CSS : "") + (opts.blame || opts.changes || opts.review ? MENU_CSS : "");
    const skeleton = html`<div class="win ${this.kind}" role="dialog" aria-label="${tr("panel.phitex_preview")}">
  <header><span>PhiTeX</span><span class="grow"></span><button class="ib" id="min" title="${tr("panel.collapse_alt_shift_p")}" aria-label="${tr("panel.collapse")}"><span class="icon">close_fullscreen</span></button></header>
  <div class="bar" role="toolbar" aria-label="PhiTeX">
    <button type="button" class="ib" id="b-side" title="${tr("panel.contents_t")}" aria-label="${tr("panel.contents")}" aria-pressed="false"><span class="icon">toc</span></button>
    <span class="split" id="split"><button type="button" class="go" id="go" title="${tr("panel.build_again_now_phitex")}"><span class="icon">refresh</span><span class="wide">${tr("panel.rebuild")}</span></button><button type="button" class="more" id="b-rec" aria-haspopup="menu" aria-expanded="false" title="${tr("panel.more_ways_build")}" aria-label="${tr("panel.more_ways_build")}"><span class="icon">expand_more</span></button></span>
    <button type="button" class="status" id="st" aria-haspopup="dialog" aria-expanded="false" title="${tr("panel.build_times")}"><b id="sttext">${tr("panel.starting")}</b><span id="stmore"></span></button>
    <span class="grow"></span>
    <span class="find" id="find" hidden><input id="findq" type="search" placeholder="${tr("panel.find")}" spellcheck="false" aria-label="${tr("panel.find_pages")}"><span id="findn"></span></span>
    <button type="button" class="ib wide" id="b-find" title="${tr("panel.find_pages_ctrl_f")}" aria-label="${tr("panel.find")}"><span class="icon">search</span></button>
    <button type="button" class="ib chg-btn" id="b-changes" title="${tr("panel.changes_see_what_changed")}" aria-label="${tr("panel.changes")}" aria-pressed="false" hidden><span class="chg-glyph" aria-hidden="true">±</span><span class="wide">${tr("panel.changes")}</span><span class="chg-badge" id="chg-n"></span></button>
    <button type="button" class="ib wide" id="pdf" title="${tr("panel.download_pdf")}" aria-label="${tr("panel.download_pdf")}"><span class="icon">download</span></button>
    <span class="pageno"><input id="pgin" value="–" aria-label="${tr("panel.page")}" inputmode="numeric" autocomplete="off"><span>/&nbsp;<span id="pgn">0</span></span></span>
    <button type="button" class="ib zoomb wide" id="b-zoom" aria-haspopup="menu" aria-expanded="false" title="${tr("panel.zoom")}"><span id="zl">${tr("panel.page_width")}</span><span id="zs">${tr("panel.fit")}</span><span class="icon">expand_more</span></button>
    <button type="button" class="ib rvb" id="b-review" title="${tr("panel.notes_changes_m")}" aria-label="${tr("panel.notes_changes")}" aria-pressed="false" hidden><span class="icon">rate_review</span><span id="rvcount"></span></button>
    <button type="button" class="ib probs" id="b-probs" aria-haspopup="dialog" aria-expanded="false" title="${tr("panel.problems")}" hidden><span id="psev"></span><span id="pcount"></span></button>
    <button type="button" class="ib" id="b-more" aria-haspopup="menu" aria-expanded="false" title="${tr("panel.more")}" aria-label="${tr("panel.more")}"><span class="icon">more_horiz</span></button>
    <span class="progress" id="prog"></span>
    <div class="menu" id="m-rec" role="menu" hidden style="left:6px;top:calc(100% + 4px)">
      <button type="button" role="menuitem" id="r-rebuild"><span class="check"></span><span>${tr("panel.rebuild")}<span class="desc">${tr("panel.build_again_with_current")}</span></span></button>
      <hr><button type="button" role="menuitem" id="r-clean"><span class="check"></span><span>${tr("panel.clean_rebuild")}<span class="desc">${tr("panel.read_project_again_build")}</span></span></button>
      <hr class="if-compare"><button type="button" role="menuitem" id="r-compare" class="if-compare"><span class="check"></span><span>${tr("panel.changes_2")}<span class="desc">${tr("panel.see_what_changed_since")}</span></span></button>
      <hr class="if-cache"><button type="button" role="menuitem" id="r-cache" class="if-cache"><span class="check"></span><span>${tr("panel.clear_cache")}<span class="desc">${tr("panel.delete_packages_formats_phitex")}</span></span></button>
    </div>
    <div class="menu timing" id="m-time" role="dialog" aria-label="${tr("panel.timing")}" hidden style="left:6px;top:calc(100% + 4px)"></div>
    <div class="menu" id="m-zoom" role="menu" hidden style="right:60px;top:calc(100% + 4px);min-width:170px">
      ${ZOOMS.map(([z, t], i) => [i === 2 ? html`<hr>` : "", html`<button type="button" role="menuitemradio" data-zoom="${z}"><span class="check"></span>${t}</button>`])}
    </div>
    <div class="menu" id="m-more" role="menu" hidden style="right:6px;top:calc(100% + 4px);min-width:250px">
      ${item("x-pdf", "download", tr("panel.download_pdf"))}
      ${item("x-log", "log", tr("panel.view_log"))}
      ${item("x-timings", "timer", tr("panel.build_timings"))}
      ${item("x-debug", "content_copy", tr("panel.copy_debug_info"))}
      ${item("x-contents", "toc", tr("panel.contents"), "t")}
      ${item("x-review", "rate_review", tr("panel.notes_changes"), "m")}
      ${item("x-find", "search", tr("panel.find"), "Ctrl+F", "narrow")}
      ${item("x-compare", "compare", tr("panel.changes_2"), "", "narrow")}
      <hr>
      ${item("x-settings", "tips", tr("panel.settings_2"))}
      ${item("x-tips", "tips", tr("panel.what_s_new"))}
      ${item("x-keys", "keyboard", tr("panel.keyboard_shortcuts"), "?")}
      ${item("x-about", "info", tr("panel.about_phitex"))}
    </div>
    <div class="tip" id="tip" role="dialog" aria-live="polite" hidden></div>
  </div>
  <div class="diffbar" id="diffbar" role="toolbar" aria-label="${tr("panel.diff")}"></div>
  <div class="body">
    <nav class="side" id="side" aria-label="${tr("panel.contents")}"></nav>
    <div class="stagebox" dir="ltr"><div class="stage" id="stage"><div class="empty" id="empty" hidden></div><div class="viewer" id="viewer"></div></div><div class="strips" id="strips"><div class="strip gone" id="gone" role="alert"><span class="why" id="gonewhy"></span><button type="button" class="x" id="gonex" title="${tr("panel.keep_viewing_these_pages")}">${tr("panel.dismiss")}</button></div><div class="strip approx" id="approx"></div><div class="strip mainask" id="mainask" role="group" aria-label="${tr("panel.main_file")}"></div><div class="strip banner" id="banner"></div></div><div class="sbar v" id="vbar" aria-hidden="true" hidden><div class="smarks" id="smarks"></div><div class="sthumb"></div></div><div class="sbar h" id="hbar" aria-hidden="true" hidden><div class="sthumb"></div></div></div><div class="ctip" id="ctip" role="tooltip" hidden></div><div id="speedchip" hidden><b id="speedms"></b><span id="stripsline"></span></div>
    <div class="opening" id="opening" hidden><div class="sheet"></div><div class="steps" aria-live="polite"><div class="what"></div><div class="track unknown"><i></i></div><div class="detail"></div><div class="hint" id="hint" hidden></div></div></div>
    <div class="menu diffset" id="diffset" role="dialog" aria-label="${tr("panel.diff_style")}"></div>
    <div class="menu logs" id="logs" role="dialog" aria-label="${tr("panel.problems")}" hidden><header><span id="logshead">${tr("panel.problems")}</span><span class="grow"></span><button type="button" class="ib" id="logsx" title="${tr("panel.close_esc")}" aria-label="${tr("panel.close")}"><span class="icon">close</span></button></header><div class="diags" id="diags" role="list"></div></div>
    <div class="dialog settings" id="settings" role="dialog" aria-label="${tr("panel.settings")}" hidden></div>
    <div class="toast" id="toast" role="status" aria-live="polite" hidden></div>
    <div class="dialog keys" id="keyhelp" role="dialog" aria-label="${tr("panel.keys")}" hidden></div>
    <div class="dialog small about" id="about" role="dialog" aria-label="${tr("panel.about_phitex_preview")}" hidden><header>${tr("panel.about_phitex")}<span class="grow"></span><button type="button" class="ib" data-close aria-label="${tr("panel.close")}"><span class="icon">close</span></button></header><div>${typeof w.about === "string" ? rich(w.about) : w.about.cloneNode(true)}</div></div>
    <div class="dialog" id="logview" role="dialog" aria-label="${tr("panel.build_log")}" hidden><header>${tr("panel.build_log")}<span class="grow"></span><button type="button" class="ib" data-close aria-label="${tr("panel.close")}"><span class="icon">close</span></button></header><pre id="logtext"></pre></div>
    <div class="dialog" id="report" role="dialog" aria-label="${tr("panel.debug_report")}" hidden>
      <header>${tr("panel.debug_report")}</header>
      <p>${tr("panel.this_report_anonymized_contains")}</p>
      <textarea id="reporttext" readonly spellcheck="false"></textarea>
      <div class="btns"><button type="button" class="btn" id="reportcopy">${tr("panel.copy")}</button><button type="button" class="btn" id="reportmail">${tr("panel.email")}</button><button type="button" class="btn" id="reportclose">${tr("panel.close")}</button></div>
    </div>
    <button type="button" class="byline" id="byline" title="${tr("panel.about_this_preview")}">${w.byline}</button>
  </div>
</div>`;
    // (the icons by name, <span class="icon">refresh</span>: inline SVG, no dependency on the page's icon font)
    for (const ic of skeleton.querySelectorAll<HTMLElement>("span.icon"))
      if (ic.className === "icon" && /^\w+$/.test(ic.textContent ?? "")) ic.replaceWith(icon(ic.textContent!, ic.textContent === "expand_more" || ic.textContent === "refresh" ? 16 : 18));
    this.root.replaceChildren(style, skeleton);
    // (what the stage shows in words, a card or a strip over the pages, in the language's direction)
    for (const id of ["#empty", "#strips"]) localize(this.$(id));
    this.host = host;
    // (hidden until the host docks it, or decides it floats: no flash of a window on load)
    host.style.display = "none";
    (document.body ?? document.documentElement).append(host);
    this.win = this.$(".win");
    // (what the host doesn't handle, not offered)
    const offer = (sel: string, on: boolean) => this.root.querySelectorAll<HTMLElement>(sel).forEach((e) => (e.hidden = !on));
    const changes = !!(opts.changes || opts.blame);
    this.ownChanges = !!opts.ownChangesButton;
    offer(".if-compare, #x-compare", changes);
    offer("#b-changes", changes && !opts.ownChangesButton);
    offer(".if-cache", !!ev.onClearCache);
    offer("#x-log", !!ev.onLog);
    offer("#x-contents, #b-side", !!opts.outline);
    offer("#x-keys", true);
    offer("#x-review, #b-review", !!opts.review);
    offer("#b-find, #x-find", !!ev.onFind);
    // (the menus: one open at a time, closed by a click elsewhere or Esc)
    const menus: [string, string][] = [["#b-rec", "#m-rec"], ["#st", "#m-time"], ["#b-zoom", "#m-zoom"], ["#b-more", "#m-more"], ["#b-probs", "#logs"]];
    this.menus = menus;
    for (const [b, m] of menus)
      this.$(b).addEventListener("click", (e) => {
        e.stopPropagation();
        if (m === "#logs") return this.diagnostics();
        // (the status names the build's errors: a click shows them, not the timings (one click away under the list))
        // (its time, "· 1.1 s", is a target of its own: the timings, errors or not)
        if (m === "#m-time" && this.statusNamesErrors() && this.$("#m-time").hidden && !(e.target as Element).closest?.("#stmore")) return this.diagnostics();
        this.menu(m);
      });
    this.root.addEventListener("click", (e) => {
      const t = e.target as HTMLElement;
      if (t.closest("[data-close]")) t.closest<HTMLElement>(".dialog")!.hidden = true;
      if (!t.closest(".menu, .tip")) this.menu(null);
    });
    this.$("#go").onclick = () => this.rebuild();
    this.$("#r-rebuild").onclick = () => (this.menu(null), this.rebuild());
    this.$("#r-clean").onclick = () => (this.menu(null), this.clean());
    this.$("#r-compare").onclick = this.$("#x-compare").onclick = () => (this.menu(null), this.changes?.setOpen(true));
    this.$("#r-cache").onclick = () => (this.menu(null), ev.onClearCache?.());
    this.$("#pdf").onclick = this.$("#x-pdf").onclick = () => (this.menu(null), ev.onPdf());
    this.$("#x-log").onclick = () => (this.menu(null), void this.showLog());
    this.$("#x-timings").onclick = (e) => (e.stopPropagation(), this.menu(null), this.timingsOpen());
    this.$("#x-debug").onclick = () => {
      this.menu(null);
      void this.debugInfo()
        .then((t) => navigator.clipboard.writeText(t))
        .then(() => this.msg(tr("panel.debug_info_copied"), false, true), () => this.msg(tr("panel.couldn_t_copy_debug"), true, true));
    };
    this.$("#x-contents").onclick = this.$("#b-side").onclick = () => (this.menu(null), this.side());
    this.$("#x-find").onclick = this.$("#b-find").onclick = () => (this.menu(null), this.find(true));
    // (What's new: the host's news where it has some (the watch: this version's
    // CHANGELOG entry), the new features' tips under it; else the tips)
    this.$("#x-tips").onclick = () => (this.menu(null), ev.onNews ? ev.onNews() : this.tips("fresh"));
    this.$("#x-settings").onclick = () => (this.menu(null), void this.settings(true));
    this.$("#x-keys").onclick = () => {
      this.menu(null);
      this.$("#keyhelp").hidden = false;
    };
    this.$("#x-about").onclick = this.$("#byline").onclick = (e) => {
      e.stopPropagation();
      this.menu(null);
      this.$("#about").hidden = !this.$("#about").hidden;
    };
    this.$("#m-zoom").onclick = (e) => {
      const z = (e.target as HTMLElement).closest<HTMLElement>("[data-zoom]")?.dataset.zoom;
      if (z) (this.menu(null), this.zoomTo(z));
    };
    this.$("#logsx").onclick = () => this.diagnostics(false);
    const pg = this.$<HTMLInputElement>("#pgin");
    pg.onfocus = () => pg.select();
    pg.onkeydown = (e) => {
      if (e.key !== "Enter") return;
      const k = Number(pg.value) - 1;
      if (Number.isInteger(k) && k >= 0 && k < this.viewer.pages) this.viewer.goTo(k);
      pg.blur();
    };
    pg.onblur = () => this.nav();
    this.$("#stage").addEventListener("pointermove", (e) => this.culpritAt(e), { passive: true });
    this.$("#stage").addEventListener("pointerleave", () => ((this.$("#ctip").hidden = true), this.$("#stage").classList.remove("onculprit")));
    this.$("#stage").addEventListener("click", (e) => void this.culpritClicked(e));
    const license = this.$("#license") as HTMLAnchorElement | null;
    if (license) license.href = opts.fileUrl?.(w.license) ?? w.license;
    this.$("#settings").onclick = (e) => void this.settingClicked(e);
    this.$("#settings").onchange = (e) => void this.settingClicked(e);
    this.$("#settings").oninput = (e) => void this.settingClicked(e);
    this.$("#min").onclick = () => this.collapse(!this.prefs.collapsed);
    this.$("#diags").onclick = (e) => {
      // (a problem's Copy for an AI assistant)
      const copy = (e.target as HTMLElement).closest<HTMLElement>(".copyai");
      if (copy) return void this.copyForAi(this.listed[Number(copy.dataset.i)]);
      // (a problem card's place)
      const at = (e.target as HTMLElement).closest<HTMLElement>(".phx-place[data-file]");
      if (at) {
        e.preventDefault();
        // (at its column: a click on main.tex:13:107 put the cursor at the line's start)
        return ev.onGoto(at.dataset.file!, Number(at.dataset.line) || 1, Number(at.dataset.col) || undefined);
      }
      const d = (e.target as HTMLElement).closest<HTMLElement>(".diag[data-line]");
      if (d) return ev.onGoto(d.dataset.file!, Number(d.dataset.line), Number(d.dataset.col) || undefined);
      // (its place once the latest lookup of the places is done: a card clicked as the build's status came in
      // said "Not on the pages" and went nowhere, its place still being looked up)
      if ((e.target as HTMLElement).closest(".timingsln")) return void this.timingsOpen();
      // (a click on a problem: its source at its line and column, and its place on the pages)
      const card = (e.target as HTMLElement).closest<HTMLElement>(".phx-card");
      const i = card ? Number(card.dataset.i) : NaN;
      if (card && this.listed[i]) {
        const d = this.listed[i];
        if (d.file && d.line) ev.onGoto(d.file, d.line, d.problem?.col ?? undefined);
      }
      if (card?.dataset.key)
        void this.placeOf(card.dataset.key).then((place) => {
          if (place) this.viewer.mark(place.k, [place.box]);
          else this.msg(tr("panel.not_on_pages_none"), false, true);
        });
    };
    // (a press outside an open menu, the problems, or a dialog closes it: anywhere, the host's page too (the path
    // crosses the shadow roots), never on the menu's own button (its toggle); a press, not a click, so a drag begun
    // inside and let go outside closes nothing. A host's own toggle pressed (Overleaf's ⚙) sees it closed by this
    // press and leaves it closed: pressClosed, till the press's click is done)
    document.addEventListener("pointerdown", (e) => {
      const path = e.composedPath();
      this.pressClosed = null;
      // (a feature tip's own buttons: the tip's, nothing else closes)
      if (path.some((n) => n instanceof Element && n.classList.contains("tip"))) return;
      for (const [b, m] of this.menus) {
        const el = this.$(m);
        if (el.hidden || path.includes(el) || path.includes(this.$(b))) continue;
        if (m === "#logs") this.diagnostics(false);
        else (el.hidden = true), this.$(b).setAttribute("aria-expanded", "false");
      }
      for (const d of this.root.querySelectorAll<HTMLElement>(".dialog:not([hidden])")) {
        if (path.includes(d)) continue;
        this.pressClosed = d;
        if (d.id === "settings") void this.settings(false);
        else d.hidden = true;
      }
    }, { capture: true });
    addEventListener("click", () => (this.pressClosed = null));
    // (Esc closes the topmost thing open, one a press: a card or a menu at the pointer (their own handlers, first), a
    // dialog, a menu or popover (Changes' its own), then a side (the review, the contents); then the pages' highlights.
    // In a text field it is the field's: the review's boxes let go of the focus, their words kept (a draft is never lost))
    const esc = (e: Event, inside: boolean) => {
      if ((e as KeyboardEvent).key !== "Escape" || e.defaultPrevented) return;
      const t = e.composedPath()[0] as HTMLElement | undefined;
      if (t?.matches?.("textarea, input:not([type=checkbox]):not([type=radio]):not([type=button]), [contenteditable=true]")) {
        if (t.closest(".rside")) (t.blur(), e.preventDefault());
        return;
      }
      const open = this.root.querySelector<HTMLElement>(".dialog:not([hidden])");
      if (!open && this.changes?.open) return;
      // (taken: Changes, under the dialog, leaves this Esc alone)
      if (open) (open.id === "settings" ? void this.settings(false) : (open.hidden = true)), e.preventDefault();
      else if (this.menus.some(([, m]) => !this.$(m).hidden)) this.menu(null), this.diagnostics(false), e.preventDefault();
      else if (!inside) return;
      else if (this.review?.isOpen) this.review.open(false), e.preventDefault();
      else if (this.contents && this.win.classList.contains("side-on")) this.side(false), e.preventDefault();
      else if (!this.escapeProblems()) this.unmark();
    };
    this.root.addEventListener("keydown", (e) => esc(e, true));
    // (Esc with the focus in the host's page (Overleaf's editor): what is open of the panel's closes, as Changes does;
    // nothing open, the key is the host's)
    // (the focus nowhere (the page's body: the watch's page is the panel) is the panel's too)
    document.addEventListener("keydown", (e) => !e.composedPath().includes(this.root.host) && esc(e, !document.activeElement || document.activeElement === document.body));
    this.$("#gonex").onclick = () => this.dismissOffline();
    addEventListener("keydown", (e) => e.key === "Escape" && this.$("#stage").classList.contains("unacked") && this.dismissOffline());
    // (a click on the dimmed pages takes the lost connection in, and does nothing else: no jump, no selection)
    this.$("#stage").addEventListener(
      "click",
      (e) => {
        if (!this.$("#stage").classList.contains("unacked")) return;
        e.stopPropagation();
        e.preventDefault();
        this.dismissOffline();
      },
      { capture: true },
    );
    window.addEventListener("keydown", (e) => {
      if (e.altKey && e.shiftKey && e.code === "KeyP") {
        e.preventDefault();
        if (!ev.onShortcut?.()) this.collapse(!this.prefs.collapsed);
      }
    });
    // (a zoom gesture over the opening's whole page: the zoom it starts from made the user's, the sheet's ease stopped first)
    this.$("#stage").addEventListener("wheel", (e) => e.ctrlKey && !(e.target as Element).closest?.(".peek") && this.ownZoom(), { capture: true, passive: true });
    this.drag();
    // (the contents' heading follows the view as it scrolls, not only the page it is on)
    let atFrame = 0;
    this.$("#stage").addEventListener("scroll", () => this.contents && !atFrame && (atFrame = requestAnimationFrame(() => ((atFrame = 0), this.contentsAt()))), { passive: true });
    this.viewer = new Viewer(this.$("#viewer"), this.$("#stage"), {
      need: (k) => ev.onNeed?.(k),
      inView: (k) => {
        this.at = k;
        this.contentsAt();
        this.nav();
        ev.onPage(k);
      },
      scale: () => this.scale(),
      box: (d, w) => pageBox(d, w),
      dbl: (k, x, y) => ev.onSyncSource?.(k, x, y),
      peer: ev.onGotoRange ? (file, pos) => ev.onGotoRange!(file, pos, pos, true) : undefined,
      selected: (sel) => (ev.onSelectPage?.(sel), this.review?.selected(sel)),
      link: ev.onLink ? (u) => ev.onLink!(u) : undefined,
      // (only where the host has a source lookup: else the viewer reads the citation from the pages)
      cited: ev.onCited ? (from, to, top) => ev.onCited!(from, to, top) : undefined,
      // (the engine's reading of a citation: the session's, given by it (citesBy); none yet, the pages')
      cites: (k, x, y) => this.citesAsk?.(k, x, y) ?? Promise.resolve(null),
      // (a link's window zoomed in: the session's drawing of that part, sharp (zoomBy); none, the pages' bitmaps enlarged)
      zoomed: (k, scale, view) => this.zoomAsk?.(k, scale, view) ?? Promise.resolve(null),
      openAt: ev.onOpenAt ? (k, top) => ev.onOpenAt!(k, top) : undefined,
      // (Back by the mouse's back button and Alt+←: the tab's history in a browser tab (the watch, the demo),
      // the button's events in VS Code's webview; Overleaf's are the browser's, they leave the project)
      backWith: this.kind === "watch" ? "history" : this.kind === "vscode" ? "buttons" : undefined,
    });
    this.extras(opts);
    if (opts.blame) {
      // (Blame's "What this commit changed" is Changes' Diff of it; a merged commit's branch from Changes' graph)
      const host: BlameHost = { ...opts.blame, compare: opts.changes?.diff ? (c) => this.changes?.diffCommit(c) : opts.blame.compare, via: opts.blame.via ?? ((c) => this.changes?.via(c.id) ?? null) };
      const bl = (this.blame = new Blame({ root: this.root, stage: this.$("#stage"), pageSize: () => this.viewer.pageSize(), dark: () => this.sheetDark() || this.win.classList.contains("paged-dark"), msg: (t, err) => this.msg(t, !!err, true), avoid: () => this.changes?.box() ?? null }, host));
      // (the pages drawn dark or light again: the bars' colours with them)
      // (a dark sheet: Dark PDF, or Page colours darker than their text)
      const darkNow = () => this.sheetDark() || this.win.classList.contains("paged-dark");
      let dark = darkNow();
      new MutationObserver(() => dark !== darkNow() && ((dark = darkNow()), bl.redraw())).observe(this.win, { attributes: true, attributeFilter: ["class"] });
    }
    if (opts.changes || opts.blame) {
      const host: ChangesHost = opts.changes ?? { log: async () => tr("panel.no_history_here") };
      this.changes = new Changes(
        { win: this.win, root: this.root, prefs: () => this.prefs.changes, savePrefs: (c) => ((this.prefs.changes = c), this.save()), msg: (t, err) => this.msg(t, !!err, true), settings: (at) => void this.settings(true, at), stage: this.$("#stage"), pageSize: () => this.viewer.pageSize() },
        host,
        this.blame ?? null,
      );
      if (!opts.ownChangesButton) this.changes.attach(this.$("#b-changes"), this.$("#chg-n"));
      // (Blame's merges and parents: the history's first page read once Blame shows)
      if (this.blame && opts.changes) this.blame.onState(() => this.blame?.on && this.changes?.readHistory());
    }
    if (opts.review) {
      const rv = (this.review = new Review(
        { root: this.root, win: this.win, stage: this.$("#stage"), viewer: this.viewer, msg: (t, err) => this.msg(t, !!err, true), scrollMarks: (m) => ((this.noteMarks = m), this.drawScrollMarks()), laidOut: () => requestAnimationFrame(() => ((this.stageSize = null), this.redraw())) },
        opts.review,
      ));
      const b = this.$("#b-review");
      // (shown only while the review is on: the user's Experimental switch)
      rv.onEnabled((on) => offer("#x-review, #b-review", on));
      b.onclick = this.$("#x-review").onclick = () => (this.menu(null), rv.open());
      rv.counts((open, pending) => {
        const n = open + pending;
        this.$("#rvcount").textContent = n ? String(n) : "";
        b.title = tr("panel.notes_open_pending", { open, pending });
      });
      new MutationObserver(() => b.setAttribute("aria-pressed", String(rv.isOpen))).observe(this.win, { attributes: true, attributeFilter: ["class"] });
      window.addEventListener("keydown", (e) => {
        if (e.key !== "m" || e.ctrlKey || e.metaKey || e.altKey || typing(e) || !rv.enabled) return;
        e.preventDefault();
        rv.open();
      });
    }
    this.darkPdf("off");
    // (keep it on screen when the window shrinks)
    window.addEventListener("resize", () => this.place());
    // (the time the tab was hidden, kept out of the wait to the first page: see shownNow)
    document.addEventListener("visibilitychange", () => {
      const now = performance.now();
      if (document.hidden) this.hiddenSince ??= now;
      else if (this.hiddenSince !== null) (this.hiddenMs += now - this.hiddenSince), (this.hiddenSince = null);
    });
    // (the stage's size as last laid out, for scale(): read when it changes,
    // not on every call, where after a page's writes it laid the view out
    // again; observed before the window's, whose redraw reads it)
    const stage = this.$("#stage");
    // (the opening's sheet fitted again with it: the stage changes size with no change to the
    // window's when the contents' column comes or goes (opened, its first outline) and when
    // the tips' room is made or given back; fitted with the window's only, the sheet stayed
    // where the pages were, under the column or past the stage's edge)
    new ResizeObserver(() => ((this.stageSize = { w: stage.clientWidth, h: stage.clientHeight }), this.fitSheet(), this.fitPages(), this.bylinePlace())).observe(stage);
    // (the pages' scrollbars, ours (scrollbars.ts): measured again as the stage or its pages change size (a zoom,
    // a resize, pages streamed in), the marks placed again with them, each at its place's share of the scroll)
    this.bars = new ScrollBars(stage, this.$(".stagebox"), this.$("#viewer"), () => this.drawScrollMarks(), [this.win]);
    new ResizeObserver(() => {
      this.fitSheet();
      if (this.docked) return this.prefs.zoom === "fit" || this.zoomNow ? this.redraw() : undefined;
      if (this.prefs.collapsed) return;
      const r = this.win.getBoundingClientRect();
      // (hidden, not yet placed: nothing to remember)
      if (r.width < 100 || r.height < 100) return;
      if (Math.abs(r.width - this.prefs.w) + Math.abs(r.height - this.prefs.h) > 2) {
        this.prefs.w = Math.round(r.width);
        this.prefs.h = Math.round(r.height);
        this.save();
        if (this.prefs.zoom === "fit") this.redraw();
      }
    }).observe(this.win);
    this.place();
    this.zoomShown();
    this.renderStatus();
    store?.load().then((p) => {
      this.prefs = { ...DEFAULTS, ...p };
      // (a zoom kept that is no zoom: Fit, and kept so)
      if (this.prefs.zoom !== zoomOf(this.prefs.zoom)) (this.prefs.zoom = zoomOf(this.prefs.zoom)), this.save();
      // (a size saved while hidden, by an older version)
      if (this.prefs.w < 300 || this.prefs.h < 180) Object.assign(this.prefs, { w: DEFAULTS.w, h: DEFAULTS.h });
      this.place();
      // (Changes' settings, as kept)
      this.changes?.kept(this.prefs.changes);
      // (the contents as the user left them, the host's copy (a VS Code webview's storage is its own each time))
      if (p.side !== undefined && p.side !== this.sideWant) (this.sideWant = p.side), (this.drawer = null), this.sideFit();
      this.linksShown();
      this.marginApply();
    });
  }

  /** The menus and popovers by their buttons. */
  private menus: [string, string][] = [];
  /** The dialog the current press closed (outside it), till its click is done: a toggle pressed then leaves it shut. */
  private pressClosed: HTMLElement | null = null;
  /** Notes and changes (opts.review). */
  review?: Review;
  /** Blame over the pages (opts.blame): shown by Changes' Blame. */
  blame?: Blame;
  /** Changes (opts.changes): the ± Changes popover; a host's own button attaches to it. */
  changes?: Changes;

  /** Open the menu `m` (closing the others; open already: closed), or close all (null). */
  private menu(m: string | null): void {
    for (const [b, el] of this.menus) {
      const on = el === m && this.$(el).hidden;
      if (el === "#logs") continue;
      this.$(el).hidden = !on;
      this.$(b).setAttribute("aria-expanded", String(on));
      if (on && el === "#m-time") this.timing();
    }
    if (m !== "#logs" && m !== null) this.diagnostics(false);
  }

  /** Rebuild: the host's (the files as they are), or its reload. */
  /** A Rebuild asked for: its build is said as one ("Rebuilt"). */
  private rebuildAsked = false;
  private rebuild(): void {
    this.rebuildAsked = true;
    this.again();
    (this.ev.onRebuild ?? this.ev.onReload).call(this.ev);
  }

  /**
   * A build asked for from the start (Rebuild, Clean rebuild): the opening
   * plays again over the pages, its steps on the sheet, until the new
   * build's first page (no "last complete render" meanwhile).
   */
  private again(): void {
    // (the last opening's sheet still diving into its page: gone now, so this one's sheet plays and that one's end never closes it)
    if (this.ending) this.stopSheet();
    this.reopen = true;
    this.typesetting = false;
    // (the new build's packages counted from none: the sheet says its own, not the last document's;
    // its steps from the first again, said at once)
    this.loadDone = -1;
    this.tally.reset();
    this.line.reset();
    this.lineNow = undefined;
    // (its first page is a first build's, "First build · 5.4 s", not a keystroke's)
    this.paints = 0;
    this.walk = null;
    this.opened = false;
    this.asked = true;
    this.sheetUp(true);
    // (the last build's pages hidden under it until the dive: the new page shows through the hole)
    this.win.classList.toggle("reopening", !!this.anim);
  }

  /**
   * Another document opens in this panel (a host's project switched): the
   * opening plays until the new first page, as a cold build's does. Nothing
   * of the last document stays: its pages, its status and its timing are
   * not this one's (never "last complete render" of another document).
   */
  opening(): void {
    this.last = null;
    this.lastStatus = null;
    this.speed = undefined;
    this.built = undefined;
    this.at = 0;
    this.$("#stage").classList.remove("stale");
    this.viewer.layout([]);
    this.again();
    this.renderStatus();
    this.nav();
  }

  /** A rebuild's opening is up (firstPending, whatever pages are here). */
  private reopen = false;

    /**
   * The place on the pages for the source (Overleaf's ← arrow), as
   * `toSource` takes it: the last single click or selection on the pages
   * while still in view, else the top of the view; null with no page shown.
   */
  spot(): { k: number; x: number; y: number } | null {
    return this.viewer.spot();
  }

  /**
   * Dock into `pane` (after `after`, filling the rest of it), or float
   * (null): the fallback when the host's layout is not found.
   */
  dock(pane: HTMLElement | null, below?: Element | null): void {
    const h = this.host.style;
    if (pane) {
      // (fill the pane under its toolbar, whatever the pane's own layout;
      // called on every content-script tick: only what changed is written,
      // so an idle tab neither lays out nor repaints)
      const top = below ? Math.max(0, below.getBoundingClientRect().bottom - pane.getBoundingClientRect().top) : 0;
      const cs = getComputedStyle(pane);
      if (cs.position === "static") pane.style.position = "relative";
      // (the pane's own background, as its PDF viewer shows it)
      if (this.win.style.getPropertyValue("--pane") !== cs.backgroundColor) this.win.style.setProperty("--pane", cs.backgroundColor);
      this.win.classList.toggle("pdf-dark", pane.classList.contains("pdf-dark-mode"));
      // (Overleaf's theme, from its body; a host that says its own, theme(), keeps it)
      if (this.pageTheme === undefined) this.win.classList.toggle("light", document.body.dataset.theme === "light");
      this.applyDark();
      if (h.top !== `${top}px` || h.position !== "absolute") Object.assign(h, { position: "absolute", left: "0", right: "0", bottom: "0", top: `${top}px`, zIndex: "12", flexDirection: "column" });
    }
    if (pane === this.docked && this.host.isConnected) return;
    this.docked = pane;
    if (pane) {
      pane.append(this.host);
      this.win.classList.add("docked");
      this.win.classList.remove("collapsed");
      this.win.setAttribute("role", "region");
    } else {
      (document.body ?? document.documentElement).append(this.host);
      Object.assign(h, { position: "", left: "", right: "", bottom: "", top: "", zIndex: "" });
      this.win.classList.remove("docked");
      this.win.setAttribute("role", "dialog");
      this.place();
    }
    this.redraw();
  }

  /** Shown or not (docked: the host's own PDF is showing instead). */
  shown(on: boolean): void {
    const display = on ? (this.docked ? "flex" : "") : "none";
    // (called on every content-script tick: a redraw only when it was hidden)
    if (this.host.style.display === display && this.wasShown === on) return;
    const was = this.wasShown;
    this.wasShown = on;
    this.host.style.display = display;
    if (on && !was) this.redraw();
    // (shown with no page yet: the sheet goes up at once, the opening chosen playing, its first
    // step said. No page ready, an opening plays: waiting for a build's own step left the pane
    // blank under "Starting phitex watch" for seconds (a second project's first open). A document
    // built already has its pages within 400 ms: the sheet is taken down then with no dive, sheetDown)
    if (on && !this.last) {
      this.step(this.firstStep(), this.lineNow?.pct, this.lineNow?.detail ?? "", true);
      if (this.firstPending()) (this.sheetUp(), this.anim && this.hints(true));
    }
  }
  private wasShown?: boolean;

  private save(): void {
    this.store?.save(this.prefs);
  }

  private place(): void {
    if (this.docked) return;
    const p = this.prefs,
      s = this.win.style;
    // (the default: bottom right, over the corner of Overleaf's PDF pane)
    const x = p.x ?? window.innerWidth - p.w - 16,
      y = p.y ?? window.innerHeight - p.h - 16;
    s.left = `${Math.max(0, Math.min(x, window.innerWidth - 120))}px`;
    s.top = `${Math.max(0, Math.min(y, window.innerHeight - 40))}px`;
    this.zoomShown();
    this.collapse(p.collapsed, false);
  }

  private collapse(on: boolean, save = true): void {
    this.prefs.collapsed = on;
    this.win.classList.toggle("collapsed", on);
    const b = this.$("#min");
    b.title = on ? tr("panel.expand_alt_shift_p") : tr("panel.collapse_alt_shift_p");
    b.replaceChildren(icon(on ? "open_in_full" : "close_fullscreen"));
    this.win.style.width = on ? "" : `${this.prefs.w}px`;
    this.win.style.height = on ? "" : `${this.prefs.h}px`;
    if (!on) this.redraw();
    if (save) this.save();
  }

    private drag(): void {
    this.$("header").onpointerdown = (d: PointerEvent) => {
      if ((d.target as HTMLElement).closest("button, .chip")) return;
      const r = this.win.getBoundingClientRect();
      const move = (m: PointerEvent) => {
        this.prefs.x = Math.max(0, Math.min(r.left + m.clientX - d.clientX, window.innerWidth - 120));
        this.prefs.y = Math.max(0, Math.min(r.top + m.clientY - d.clientY, window.innerHeight - 40));
        this.win.style.left = `${this.prefs.x}px`;
        this.win.style.top = `${this.prefs.y}px`;
      };
      window.addEventListener("pointermove", move);
      window.addEventListener(
        "pointerup",
        () => {
          window.removeEventListener("pointermove", move);
          this.save();
        },
        { once: true },
      );
    };
  }

  /** Packages on their way after the first page, and a build running on: said in the bar, or in the corner. */
  private pkgNow?: { fetched: Fetched; source: string; quiet: number };
  /** The packages' note, drawn calmly (sheetline.ts): at most four times a second, the latest. */
  private toastLine = new Calm<{ title: string; detail: string }>((t) => this.toast("pkgs", { ...t, pct: undefined, icon: "download" }));
  private buildSince = 0;
  private actTick: ReturnType<typeof setInterval> | undefined;

  private prepSince = 0;
  /** A build of the core's (`on`) or its end: past 400 ms the status says so. */
  preparing(on: boolean): void {
    // (a host that shows its builds itself, the CLI's status bar: not said here)
    if (!this.words.preparing) return;
    this.prepSince = on ? this.prepSince || performance.now() : 0;
    this.activity();
  }

  /** A streamed open's pages so far (before the first: the sheet's step; after: the status's page). */
  private streamed: number | undefined;
  /** The engine makes the format (not cached: once per PhiTeX update), before the document. */
  private making = false;
  streaming(s: { pages: number; phase: string } | null): void {
    this.streamed = s ? s.pages : undefined;
    this.making = s?.phase === "format";
    // (a folder watch's document waiting for another's build: said, not "Typesetting")
    this.queued = s?.phase === "queued";
    if (s && this.firstPending()) (this.typesetting = true), this.sayTypesetting();
    this.activity();
  }

  /** A folder watch's build waits for another document's (`queued`). */
  private queued = false;

  busy(on: boolean): void {
    if (!on) this.queued = false;
    this.buildSince = on ? this.buildSince || performance.now() : 0;
    // (the strip over the last pages: none while a build runs, said once one settles without a page:
    // by the status that follows its end, not by the one from before it, which may be of no page
    // yet (a diff's first build: its pages shown before its first page, the strip flashed))
    if (on && this.lastStatus) this.stale(this.lastStatus);
    this.activity();
  }

  /** The bar's status, the progress line, and in a host without the bar the corner's note: never silent while the writer waits. */
  private activity(): void {
    const now = performance.now();
    // (a burst's end: nothing asked for in PKG_QUIET ms)
    if (this.pkgNow?.quiet && now - this.pkgNow.quiet > PKG_QUIET) this.pkgNow = undefined;
    const p = this.pkgNow;
    const prep = !!this.prepSince && now - this.prepSince > 400;
    const long = (!!this.buildSince && now - this.buildSince > 400) || prep;
    if (long || this.buildSince || this.prepSince || p) this.actTick ??= setInterval(() => this.activity(), 250);
    else (clearInterval(this.actTick), (this.actTick = undefined));
    this.renderStatus();
    // (before any page, the sheet says it all)
    if (!this.last && this.viewer.pages === 0) return;
    // (one shape, as the sheet's: "Fetching packages from Shelf", "3 fetched · 120 KB · tikz-cd")
    if (p) return this.toastLine.set({ title: known(p.source) ? tr("panel.fetching_packages_from", { source: p.source }) : tr("panel.fetching_packages"), detail: fetchedLine(p.fetched) });
    this.toastLine.reset();
    if (this.toastKind === "pkgs") this.toast("pkgs", null);
    // (no bar: the rest of a long build in the corner, quietly; with the bar its status says it)
    if (this.ownBar) return;
    if (long && this.words.preparing) {
      const s = ((now - (this.buildSince || this.prepSince)) / 1000) | 0;
      // (what the core says it does: the format, the pages it ships, else typesetting; nothing guessed from earlier builds)
      const what = this.making ? `${MAKING}…` : this.streamed ? tr("panel.typesetting_page", { page: this.streamed + 1 }) : tr("panel.typesetting_2");
      this.toast("build", { title: what, detail: s >= 2 ? ltr(`${s} s`) : "", pct: null, icon: "refresh" });
    } else if (this.toastKind === "build") this.toast("build", null);
  }

  /** The bar's status: what is running, or how the last build went and how fast. */
  private renderStatus(): void {
        const now = performance.now();
    // (a build shipping its pages as it goes (streamed) is running from its first page: never "Built" in the middle of it)
    const running = (!!this.buildSince && (now - this.buildSince > 400 || !!this.streamed)) || (!!this.prepSince && now - this.prepSince > 400) || !!this.pkgNow;
    const errs = this.lastStatus?.diagnostics?.filter((d) => d.severity === "error").length ?? 0;
    let t: string, m = "", err = false;
    if (this.offline) (t = tr("panel.disconnected")), (err = true);
    else if (this.queued) t = tr("panel.waiting_for_another_document");
    // (an opening up: its step (loading the compiler, fetching, typesetting), not "Building…")
    else if (this.firstPending() && this.stepNow) t = this.stepNow;
    else if (this.pkgNow) (t = tr("panel.fetching_packages_2")), (m = tr("panel.fetched", { done: this.pkgNow.fetched.done }));
    else if (running) {
      const s = (now - (this.buildSince || this.prepSince)) / 1000;
      t = this.making ? `${MAKING}…` : this.streamed ? tr("panel.typesetting_page", { page: this.streamed + 1 }) : tr("panel.typesetting_2");
      m = s >= 1 ? ltr(`${s < 10 ? s.toFixed(1) : Math.round(s)} s`) : "";
    } else if (this.warm) (t = tr("panel.preparing_instant_typing")), (m = ltr(`${Math.round((Date.now() - this.warm.since) / 1000)} s`));
    else if (!this.last && this.viewer.pages === 0 && !this.$("#empty").hidden) (t = errs ? tr("panel.stopped_with_errors", { n: errs }) : tr("panel.no_page_yet")), (err = !!errs);
    // (an opening up, a rebuild's too: its step, not the last build's status)
    else if (this.reopen || (!this.last && this.viewer.pages === 0)) t = this.stepNow || tr("panel.opening");
    // (the time, errors or not: "Built with 2 errors · 42 ms")
    // (the first error named, so it is seen before any click: "4 errors · Undefined command \foo, main.tex:13")
    else if (errs) {
      const e = this.lastStatus!.diagnostics!.find((d) => d.severity === "error")!;
      t = `${tr("panel.n_errors", { n: errs })} · ${e.message}${e.file && e.line ? `, ${e.file.split("/").pop()}:${e.line}` : ""}`;
      m = this.latest() ? dur(this.latest()!.ms) : "";
      err = true;
    }
    // (a build that changed nothing: "Up to date", no time (never "built in 0 ms"))
    // (built, its pages laid out, none drawn yet: never "Built" over a blank page (the first came 11 s after "Built · 709 ms"))
    else if (!this.drewOnce && this.viewer.pages > 0 && !this.reopen) (t = tr("panel.drawing_pages")), (m = "");
    else (t = this.latest()?.label ?? tr("panel.built")), (m = this.latest() && !this.latest()!.still ? dur(this.latest()!.ms) : "");
    // (drawn calmly: at most four times a second, the latest, so a reader can follow it; the state below is said at once)
    this.stLine.set({ t, m, err });
    const was = this.statusNow;
    if (was.text !== t || was.more !== m || was.err !== err || was.busy !== running) {
      this.statusNow = { text: t, more: m, err, busy: running };
      queueMicrotask(() => this.emit());
    }
    this.$("#prog").classList.toggle("on", running || (!this.last && this.viewer.pages === 0 && !this.offline && this.$("#empty").hidden === true));
    this.$("#split").classList.toggle("busy", running);
  }

  /** The status's words on the bar, drawn calmly (sheetline.ts's Calm); its slot is a fixed width (print.ts), so nothing beside it moves. */
  private stLine = new Calm<{ t: string; m: string; err: boolean }>(({ t, m, err }) => {
    this.$("#sttext").textContent = t;
    this.$("#stmore").textContent = m ? `· ${m}` : "";
    const st = this.$("#st");
    st.classList.toggle("err", err);
    // (two targets when the status names errors: its words the problems, its time the timings)
    st.title = err && m ? tr("panel.click_see_problems", { status: t }) : tr("panel.click_for_build_times", { status: m ? `${t} · ${m}` : t });
    this.$("#stmore").title = m ? tr("panel.build_times") : "";
  });

    /** The status as last said (ViewState.status: a host's toolbar shows it). */
  private statusNow: ViewState["status"] = { text: "", more: "", err: false, busy: false };

  /** Packages still on their way before the first page, so a stop reads as one only once they are in. */
  private pkgBusy = false;

  /**
   * Before any page: a build that stopped at an error says so, in place of
   * the sheet (a stopped job's PDF is unfinished: no page to draw).
   */
  private stopped(): boolean {
    if (this.engineNow && !this.engineNow.ready) return this.engineCard(this.engineNow.engine, null);
    if (this.last || this.pkgBusy) return false;
    const e = this.lastStatus?.diagnostics?.find((d) => d.severity === "error");
    if (!e) return false;
    // (fontspec, unicode-math, polyglossia: a XeLaTeX/LuaLaTeX project, which pdfTeX can't run)
    const needed = errorNeeds(e.message);
    if (needed) return this.engineCard(needed, e.message);
    const card = this.card();
    // (the engine itself gave out: its sentence, its dump folded away)
    if (e.code === "engine") {
      card.querySelector("h3")!.textContent = tr("panel.phitex_s_engine_stopped");
      card.querySelector(".count")!.textContent = e.message;
      card.querySelector(".note")!.textContent = tr("panel.your_document_probably_fine");
      if (e.detail) card.append(foldedDetail(e.detail, tr("panel.engine_details")));
      this.reportLink(card);
      return true;
    }
    card.querySelector("h3")!.textContent = tr("panel.build_stopped_before_first");
    card.querySelector(".count")!.textContent = e.message + (e.file && e.line ? ` (${e.file}:${e.line})` : "");
    card.querySelector(".note")!.textContent = this.words.stopped;
    // (the wrong main file is a common reason: another one a pick away, the one built selected)
    if (this.mainFiles.names.length > 1 && this.mainFiles.main) {
      const row = html`<div class="btns mainrow"><span>${tr("panel.not_main_file")}</span></div>`.firstElementChild as HTMLElement;
      row.append(this.mainSelect());
      card.append(row);
    }
    this.reportLink(card);
    return true;
  }

  /** The card in place of the pages (the sheet gone): its heading, its line, its note. */
  private card(): HTMLElement {
    this.stopSheet();
    const empty = this.$("#empty");
    empty.innerHTML = `<div class="card"><h3></h3><div class="count"></div><div class="note"></div></div>`;
    empty.hidden = false;
    queueMicrotask(() => this.renderStatus());
    return empty.querySelector<HTMLElement>(".card")!;
  }

  /** "Copy debug info" under a card, if reports are wired. */
  private reportLink(card: Element): void {
    if (!this.ev.onReport) return;
    const b = document.createElement("button");
    b.className = "reportbtn";
    b.textContent = tr("panel.copy_debug_info_2");
    b.onclick = () => void this.report();
    card.append(b);
  }

  /** The engine the session runs, as it last said. */
  private engineNow?: { engine: Engine; ready: boolean };
  /** A XeLaTeX project shown approximated with pdfLaTeX (fonts substituted). */
  approx = false;

  engine(e: { engine: Engine; ready: boolean; approx?: boolean }): void {
    this.engineNow = e;
    this.approx = !!e.approx;
    const a = this.$("#approx");
    a.classList.toggle("on", this.approx);
    this.placeStrips();
    a.textContent = tr("panel.approximate_preview_this_project", { label: ENGINES[e.engine].label, realPdf: this.words.realPdf });
    if (!e.ready) this.stopped();
    else if (this.$("#empty").querySelector(".engine")) this.$("#empty").hidden = true;
  }

  /**
   * The project needs `want` (its preamble, or `error`, a build that
   * stopped, says so): which engine to run it with, as buttons.
   */
  private engineCard(want: Engine, error: string | null): boolean {
    const ready = ENGINES[want].ready;
    const card = this.card();
    card.classList.add("engine");
    card.style.setProperty("--sev", "var(--ph-info)");
    card.insertAdjacentHTML("beforeend", `<div class="btns"></div>`);
    card.querySelector("h3")!.textContent = error
      ? tr(want === "lualatex" ? "panel.needs_lualatex" : "panel.needs_xelatex_or_lualatex")
      : tr("panel.this_project_runs_with", { label: ENGINES[want].label });
    card.querySelector(".count")!.textContent = error ?? tr("panel.its_preamble_loads_package");
    card.querySelector(".note")!.textContent = ready
      ? tr("panel.run_with", { label: ENGINES[want].label })
      : [tr("panel.engine_not_supported_yet", { label: ENGINES[want].label }), this.words.notReady, tr("panel.try_pdflatex_without")].filter(Boolean).join(" ");
    const btns = card.querySelector(".btns")!;
    // (a build that stopped: the engines it asks for; running one already: back to pdfLaTeX)
    const offer: Engine[] = this.engineNow?.engine === want ? ["pdflatex"] : want === "xelatex" ? ["xelatex", "lualatex"] : [want];
    for (const e of offer) {
      const b = document.createElement("button");
      b.className = "btn";
      b.textContent = e === "pdflatex" ? tr("panel.try_pdflatex_anyway") : tr(ENGINES[e].ready ? "panel.use_engine" : "panel.use_engine_coming_soon", { label: ENGINES[e].label });
      b.title = e === "pdflatex" ? tr("panel.use_pdflatex_for_this") : tr("panel.use_for_this_project");
      b.onclick = () => this.ev.onEngine?.(e);
      btns.append(b);
    }
    return true;
  }

  /** The level and line a host's toolbar shows (ViewState's chip). */
  private chip = { level: "ok", text: tr("panel.starting_2"), title: tr("panel.status") };

  /** The problems' culprits underlined on the pages: the latest status's, a later one replacing an earlier still being looked up. */
  private culpritsSeq = 0;
  /** Whether they are (the ⋯ menu's Underline problems, remembered on this machine); the last status's problems, and those drawn (by data-i). */
  private culpritsOn = true;
  private culpritDiags: Diagnostic[] = [];
  private culpritsDrawn: { file: string; range: [number, number]; severity: "error" | "warning"; message: string; line: number | null; excerpt: Problem["excerpt"] }[] = [];
  /** Their places as drawn (by data-i): each one's boxes on the pages. */
  private culpritsFound: { k: number; boxes: [number, number, number, number][]; severity: "error" | "warning"; i: number; rule?: "overfull" | "underfull"; amount?: number }[][] = [];
  /** What the underlines drawn (or being looked up) are of: the problems and the pages' hashes. A build's every status repeats them. */
  private culpritsOf = "";
  /** The pages' hashes as last laid out. */
  private pageHashes: string[] = [];
  private async underline(diags: Diagnostic[]): Promise<void> {
    if (!this.ev.onBoxes) return;
    this.culpritDiags = diags;
    // (off: nothing of them on the pages, neither the lines nor their marks beside the scrollbar)
    if (!this.culpritsOn) return void (++this.culpritsSeq, (this.culpritsOf = ""), (this.culpritsFound = []), this.viewer.culprits([]), (this.$("#ctip").hidden = true), (this.problemMarks = []), this.drawScrollMarks());
    const want = diags
      .filter((d): d is Diagnostic & { problem: { severity: string; file: string; range: [number, number] } } => !!d.problem?.file && !!d.problem.range && d.problem.severity !== "note")
      .filter((d) => !this.hiddenKinds.has(kindOf(d)))
      .map((d) => {
        const k = kindOf(d);
        const amount = Number(/\(([\d.]+)pt too (?:wide|high)\)/.exec(d.message)?.[1]) || undefined;
        return { file: d.problem.file, range: d.problem.range, severity: d.problem.severity === "warning" ? ("warning" as const) : ("error" as const), message: d.message, rule: k === "overfull" || k === "underfull" ? k : undefined, amount, line: d.problem.line ?? d.line ?? null, excerpt: d.problem.excerpt ?? null };
      })
      .sort((a, b) => (a.severity === b.severity ? 0 : a.severity === "error" ? -1 : 1))
      .slice(0, 20);
    // (the same problems on the same pages: the same boxes, drawn already)
    const of = JSON.stringify([want, this.pageHashes, [...this.hiddenKinds]]);
    if (of === this.culpritsOf) return;
    this.culpritsOf = of;
    const seq = ++this.culpritsSeq;
    let looked = () => {};
    this.placesLooked = new Promise((ok) => (looked = ok));
    const asked = await Promise.all(want.map((w, i) => this.ev.onBoxes!(w.file, w.range[0], w.range[1]).then((hits) => hits && hits.map((h) => ({ ...h, severity: w.severity, i, rule: w.rule, amount: w.amount })), () => [])));
    // (a newer status came while these were looked up: its own call draws them)
    if (seq !== this.culpritsSeq) return looked();
    // (a place not known yet (null: a page's origins not made, a build's pages
    // streaming or a diff's before its build is in) is not "nowhere": the
    // same problem keeps the place it was drawn at till the origins come and
    // origins() looks again. Taken for none, its marks went while a diff was
    // typeset, and Stop comparing meanwhile left the problems none)
    const was = new Map(this.culpritsDrawn.map((w, i) => [JSON.stringify(w), this.culpritsFound[i] ?? []]));
    const found = asked.map((f, i) => f ?? (was.get(JSON.stringify(want[i])) ?? []).map((h) => ({ ...h, i })));
    this.culpritsFound = found;
    this.culpritsDrawn = want;
    this.viewer.culprits(found.flat());
    // (each problem's place on the pages, for its card's link and the scrollbar)
    this.culpritPlaces = new Map(want.map((w, i) => [`${w.file}\0${w.range[0]}`, found[i][0] ? { k: found[i][0].k, box: found[i][0].boxes[0] } : null]));
    looked();
    this.problemMarks = want.flatMap((w, i) => (found[i][0]?.boxes[0] ? [{ k: found[i][0].k, y: found[i][0].boxes[0][1], cls: w.severity, title: w.message, p: w, box: found[i][0].boxes[0] }] : []));
    this.drawScrollMarks();
  }

  /** The latest lookup of the problems' places, done (a newer one replaces it while it runs). */
  private placesLooked: Promise<void> = Promise.resolve();
  /** A problem's place (by its card's key) once the latest lookup is done, whatever replaced it meanwhile. */
  private async placeOf(key: string): Promise<{ k: number; box: [number, number, number, number] } | null | undefined> {
    for (let p = this.placesLooked; ; p = this.placesLooked) {
      await p;
      if (p === this.placesLooked) return this.culpritPlaces.get(key);
    }
  }
  /** Each problem's first place on the pages, by its file and byte (a card's "on the page"). */
  private culpritPlaces = new Map<string, { k: number; box: [number, number, number, number] } | null>();
  /** The scrollbar's marks: the problems' places, and the diff's changes (diffMarks). */
  private problemMarks: ScrollMark[] = [];
  private changeMarks: ScrollMark[] = [];
  /** The review's notes and pending changes (review.ts), beside the scrollbar too. */
  private noteMarks: ScrollMark[] = [];

  /** The diff's changes' places (page from 0, height in PDF points), marked along the scrollbar; none: gone. */
  diffMarks(changes: { k: number; y: number; title: string }[]): void {
    this.changeMarks = changes.map((c) => ({ ...c, cls: "change" }));
    this.drawScrollMarks();
  }

  /**
   * The marks in the pages' scrollbar's track (scrollbars.ts), each at its
   * place's share of the whole scroll, the thumb over them: hovered, what it is (a problem: the underline's tip, its
   * line and file:line; a change: its title) beside it; clicked, the pages
   * there, a problem's place flashed.
   */
  private drawScrollMarks(): void {
    const el = this.$("#smarks");
    const marks = [...this.problemMarks, ...this.changeMarks, ...this.noteMarks];
    const fr = marks.length ? this.viewer.fractions(marks) : [];
    el.replaceChildren();
    marks.forEach((m, i) => {
      if (fr[i] < 0) return;
      const t = document.createElement("i");
      t.className = m.cls;
      t.setAttribute("aria-label", m.title);
      // (its place's share of the scroll, the same share of the track: the thumb's own measure)
      t.dataset.f = String(fr[i]);
      t.style.top = `${(fr[i] * 100).toFixed(3)}%`;
      t.onmouseenter = () => this.markTip(t, m);
      t.onmouseleave = () => (this.$("#ctip").hidden = true);
      t.onclick = () => {
        this.$("#ctip").hidden = true;
        if (m.go) return m.go();
        this.viewer.scrollToPlace(m.k, m.y);
        if (m.box) this.viewer.mark(m.k, [m.box], false);
      };
      el.append(t);
    });
    this.bars?.marks(el.childElementCount > 0);
  }
  /** The pages' scrollbars (scrollbars.ts). */
  private bars?: ScrollBars;

  /** A scrollbar mark's tip, left of the mark, at its height. */
  private markTip(t: HTMLElement, m: ScrollMark): void {
    const tip = this.$("#ctip");
    tip.dataset.i = "";
    tip.className = `ctip ${m.p?.severity ?? "change"}`;
    if (m.p) tip.replaceChildren(icon(m.p.severity, 14), culpritTip(m.p, tr("panel.click_show_on_page")));
    else tip.replaceChildren(html`<div class="txt"><div>${m.title}</div></div>`);
    tip.hidden = false;
    const body = this.$(".body").getBoundingClientRect(), r = t.getBoundingClientRect();
    tip.style.left = `${Math.max(8, r.left - body.left - tip.offsetWidth - 10)}px`;
    tip.style.top = `${Math.max(8, Math.min(body.height - tip.offsetHeight - 8, r.top - body.top - tip.offsetHeight / 2))}px`;
  }

  /** The underlines on or off. */
  private culpritsShown(on: boolean): void {
    this.culpritsOn = on;
    void this.underline(this.culpritDiags);
  }

  /** The pages' origins came after the problems did: their underlines looked up again (the memo held an answer with no pages). */
  origins(): void {
    this.culpritsOf = "";
    void this.underline(this.culpritDiags);
    // (the notes' and changes' marks looked up again in the new origins)
    this.review?.refresh();
    this.blame?.refresh();
  }

  /** The underline under the pointer (a few pixels round it: the line is thin), and its problem. */
  private culpritHit(e: MouseEvent): { el: HTMLElement; p: Panel["culpritsDrawn"][number] } | null {
    if (!this.culpritsDrawn.length) return null;
    const el = [...this.root.querySelectorAll<HTMLElement>(".slot .culprit")].find((m) => {
      const r = m.getBoundingClientRect();
      return e.clientX >= r.left - 2 && e.clientX <= r.right + 2 && e.clientY >= r.top - 2 && e.clientY <= r.bottom + 5;
    });
    const p = el && this.culpritsDrawn[Number(el.dataset.i)];
    return el && p ? { el, p } : null;
  }

  /**
   * The pointer over an underline: its problem under it, what it is about
   * (an undefined command's name, the message alone does not say it), its
   * line as TeX read it, the culprit marked, and where (file:line); a click
   * goes there.
   */
  private culpritAt(e: PointerEvent): void {
    const tip = this.$("#ctip");
    const hit = e.buttons ? null : this.culpritHit(e);
    this.$("#stage").classList.toggle("onculprit", !!hit);
    if (!hit) return void (tip.hidden = true);
    const { el, p } = hit;
    if (tip.hidden || tip.dataset.i !== el.dataset.i) {
      tip.dataset.i = el.dataset.i;
      tip.className = `ctip ${p.severity}`;
      tip.replaceChildren(icon(p.severity, 14), culpritTip(p));
      tip.hidden = false;
    }
    const body = this.$(".body").getBoundingClientRect(), r = el.getBoundingClientRect();
    const left = Math.max(8, Math.min(body.width - tip.offsetWidth - 8, e.clientX - body.left - 12));
    const below = r.bottom - body.top + 8;
    tip.style.left = `${left}px`;
    tip.style.top = `${below + tip.offsetHeight > body.height - 8 ? r.top - body.top - tip.offsetHeight - 6 : below}px`;
  }

  /** A click on an underline (not a drag's end, nothing selected): the editor to its culprit, selected; a host with no ranges, to its line. */
  private async culpritClicked(e: MouseEvent): Promise<void> {
    if (e.detail !== 1 || e.button !== 0) return;
    const sel = this.root.ownerDocument.getSelection();
    if (sel && !sel.isCollapsed) return;
    const hit = this.culpritHit(e);
    if (!hit) return;
    const { file, range, line } = hit.p;
    const text = this.ev.onGotoRange ? await this.ev.onSource(file).catch(() => null) : null;
    if (text != null) this.ev.onGotoRange!(file, charOffset(text, range[0]), charOffset(text, range[1]), true);
    else this.ev.onGoto(file, line ?? 1);
  }

  status(s: Status): void {
    // (the errors as a reader wants them: the cause first, in plain words (diagnostics.ts))
    s = { ...s, diagnostics: plainDiagnostics(s.diagnostics ?? []) };
    this.lastStatus = s;
    queueMicrotask(() => this.stopped());
    const diags = s.diagnostics ?? [];
    void this.underline(diags);
    const worst = diags[0]?.severity;
    const partial = !!s.pending || s.pages === 0;
    this.chip = {
      level: worst === "error" ? "error" : partial || worst === "warning" ? "warning" : "ok",
      text: `${tr("panel.n_pages", { n: s.pages })}${s.pending ? tr("panel.partial") : ""}`,
      title:
        (s.pending ? tr("panel.parts_could_not_be", { pending: s.pending }) : "") +
        (diags.length ? tr("panel.n_diagnostics", { n: diags.length }) : tr("panel.no_problems_found")) +
        (s.file ? tr("panel.editing", { file: s.file }) : ""),
    };
    const list = this.$("#diags");
    list.innerHTML = "";
    // (the filters: each kind there is, its count, on or off; what is off is
    // gone from the list, the page's marks and the scrollbar's)
    const byKind = new Map<Kind, number>();
    for (const d of diags) byKind.set(kindOf(d), (byKind.get(kindOf(d)) ?? 0) + 1);
    if (byKind.size > 1 || this.hiddenKinds.size) {
      const f = document.createElement("div");
      f.className = "kinds";
      f.setAttribute("role", "group");
      f.setAttribute("aria-label", tr("panel.show"));
      for (const [k, name] of KINDS) {
        const n = byKind.get(k);
        if (!n) continue;
        const b = document.createElement("button");
        b.type = "button";
        b.dataset.kind = k;
        b.setAttribute("aria-pressed", String(!this.hiddenKinds.has(k)));
        b.textContent = `${name} ${n}`;
        b.onclick = (e) => (e.stopPropagation(), this.toggleKind(k));
        f.append(b);
      }
      list.append(f);
    }
    // (the first `listedMax`; the rest a click away, 50 at a time or all)
    const shown = diags.filter((d) => !this.hiddenKinds.has(kindOf(d)));
    this.listed = shown.slice(0, this.listedMax);
    for (const [i, d] of this.listed.entries()) {
      // (each error and warning: its own Copy for an AI assistant)
      const copy = d.severity === "error" || d.severity === "warning" ? copyBtn(i) : null;
      // (every problem as a card, laid out alike: one the build told whole with its places, one told
      // as a message and a line made into one (a source check's, a host's), its detail its note)
      const prob: Problem | null = d.problem ?? (d.code === "engine" ? null : asProblem(d));
      if (prob) {
        const card = document.createElement("ol");
        card.className = "phx-card phx-inline";
        card.dataset.i = String(i);
        card.setAttribute("role", "listitem");
        card.replaceChildren(problemNode(prob));
        if (copy) card.firstElementChild!.prepend(copy);
        // (a click on the card: its place on the pages; its file:line link: the editor)
        if (prob.file && prob.range) {
          card.dataset.key = `${prob.file}\0${prob.range[0]}`;
          card.title = tr("panel.click_show_on_page_2");
        }
        list.append(card);
        // (the line scrolled to its culprit, marked: a long line showed its start, the error past its end)
        for (const pre of card.querySelectorAll<HTMLElement>(".phx-excerpt")) {
          const m = pre.querySelector("mark");
          if (m) requestAnimationFrame(() => (pre.scrollLeft = Math.max(0, m.offsetLeft - pre.offsetLeft - pre.clientWidth / 3)));
        }
        continue;
      }
      const row = document.createElement("div");
      row.className = `diag ${d.severity}`;
      row.setAttribute("role", "listitem");
      if (d.file && d.line) {
        row.dataset.file = d.file;
        row.dataset.line = String(d.line);
        row.title = tr("panel.go", { file: d.file, line: d.line });
      }
      row.replaceChildren(html`${copy}<span class="where"></span><div class="text"></div>`);
      row.querySelector(".text")!.textContent = d.message;
      if (d.detail && d.code === "engine") row.append(foldedDetail(d.detail, tr("panel.engine_details")));
      else if (d.detail) {
        const pre = document.createElement("pre");
        pre.className = "detail";
        pre.textContent = d.detail;
        row.append(pre);
      }
      row.querySelector(".where")!.textContent = d.file ? (d.line ? tr("panel.file_line", { file: d.file, line: d.line }) : d.file) : "";
      list.append(row);
    }
    if (shown.length > this.listed.length) {
      const left = shown.length - this.listed.length;
      const more = document.createElement("div");
      more.className = "diag info more";
      const next = document.createElement("button");
      next.type = "button";
      next.textContent = left > 50 ? tr("panel.show_50_more_left", { left }) : tr("panel.show_more", { left });
      next.onclick = (e) => (e.stopPropagation(), this.listMore(50));
      more.append(next);
      if (left > 50) {
        const all = document.createElement("button");
        all.type = "button";
        all.textContent = tr("panel.show_all");
        all.onclick = (e) => (e.stopPropagation(), this.listMore(Infinity));
        more.append(all);
      }
      list.append(more);
    }
    // (the timings, one click away: the status opens this list when it names errors)
    const tl = document.createElement("button");
    tl.type = "button";
    tl.className = "reportbtn timingsln";
    tl.textContent = tr("panel.build_timings_2");
    list.append(tl);
    if (this.ev.onReport) {
      const b = document.createElement("button");
      b.className = "reportbtn";
      b.textContent = tr("panel.report_problem");
      b.onclick = (e) => (e.stopPropagation(), void this.report());
      list.append(b);
    }
    // (the bar's count: errors, else warnings; info is listed, not counted)
    const count = (sev: string) => diags.filter((d) => d.severity === sev).length;
    const errors = count("error"), warnings = count("warning");
    const pb = this.$("#b-probs");
    pb.hidden = !errors && !warnings;
    pb.className = `ib probs ${errors ? "error" : "warning"}`;
    pb.title = tr("panel.errors_and_warnings", { errors, warnings });
    this.$("#psev").replaceChildren(icon(errors ? "error" : "warning", 16));
    this.$("#pcount").textContent = String(errors || warnings);
    this.$("#logshead").textContent = diags.length ? (errors && warnings ? tr("panel.errors_and_warnings", { errors, warnings }) : errors ? tr("panel.n_errors", { n: errors }) : warnings ? tr("panel.n_warnings", { n: warnings }) : tr("panel.notes")) : tr("panel.no_problems");
    // (the list opened by itself only when there are no pages for it to cover; problems that changed close it again)
    const nopages = s.pages === 0 && !this.last;
    const key = this.problemsKey();
    if (key !== this.shownKey) {
      this.shownKey = key;
      this.diagnostics(nopages && errors > 0 && key !== this.dismissed);
    }
    if (!diags.length) this.diagnostics(false);
    this.stale(s);
    this.renderStatus();
    queueMicrotask(() => this.emit());
  }

  /** The problems listed (by the rows' data-i). */
  private listed: Diagnostic[] = [];
  /** How many problems the list shows (50, then more as asked: "Show 50 more", "Show all"). */
  private listedMax = 50;

  /** `n` more problems listed (Infinity: all), the list drawn again where it is. */
  private listMore(n: number): void {
    this.listedMax += n;
    if (this.lastStatus) this.status(this.lastStatus);
  }

  /**
   * Copy for an AI assistant: one problem with what an assistant needs to
   * explain it: its place, message, TeX's notes, help and suggestions, the
   * macros it was in, the files that included its file, its source lines
   * around it, the main file's preamble (the packages and definitions), the
   * other problems listed, and the log where it was met (and its end, for
   * an error). On the clipboard, nothing sent.
   */
  private async copyForAi(d: Diagnostic | undefined): Promise<void> {
    if (!d) return;
    const p = d.problem;
    const file = p?.file ?? d.file, line = p?.line ?? d.line;
    const main = this.lastStatus?.main ?? this.mainFiles.main;
    const source = async (f: string) => (await this.ev.onSource(f).catch(() => null))?.split("\n") ?? null;
    const numbered = (lines: string[], from: number, to: number, at?: number) =>
      lines.slice(from - 1, to).map((t, i) => `${String(from + i).padStart(4)}${from + i === at ? ">" : " "} ${t}`);
    const parts: string[] = [
      `I'm writing a LaTeX document (built with PhiTeX, a pdfLaTeX/XeLaTeX-compatible engine) and the build reports this ${d.severity}. What is wrong, and how do I fix it in my source?`,
      "",
      `## The ${d.severity}`,
      `${d.message}${file ? ` (${file}${line ? `, line ${line}${p?.col ? `, column ${p.col}` : ""}` : ""})` : ""}${p?.code ? ` [${p.code}]` : ""}`,
    ];
    if (p?.notes.length) parts.push(...p.notes.map((n) => `- ${n}`));
    if (p?.context.length) parts.push(`Inside these macros: ${p.context.map((m) => `\\${m.name.replace(/^\\/, "")} (${m.before}‸${m.after})`).join(" ← ")}`);
    if (p?.included.length) parts.push(`This file was included from: ${p.included.map((i) => `${i.file}:${i.line}`).join(" ← ")}`);
    if (p?.help.length || p?.suggestions.length) parts.push(`PhiTeX's hint: ${[...(p?.help ?? []), ...(p?.suggestions ?? [])].join(" ")}`);
    // (the source around it: fifteen lines each side, the problem's marked)
    const lines = file ? await source(file) : null;
    if (lines && line) parts.push("", `## ${file}, lines around ${line}`, "```latex", ...numbered(lines, Math.max(1, line - 15), Math.min(lines.length, line + 15), line), "```");
    else if (p?.excerpt) parts.push("", "## The source line", "```latex", p.excerpt.text, "```");
    // (the main file's preamble: the class, the packages, the definitions; at most 120 lines)
    const mainLines = main ? (main === file ? lines : await source(main)) : null;
    if (main && mainLines) {
      const end = mainLines.findIndex((l) => /\\begin\s*\{document\}/.test(l));
      const upto = Math.min(end >= 0 ? end + 1 : 60, 120);
      if (!(main === file && line && line <= upto + 15)) parts.push("", `## The preamble of ${main}`, "```latex", ...numbered(mainLines, 1, upto), "```");
    }
    // (the other problems, one line each: a cause is often one of them)
    const others = this.listed.filter((x) => x !== d && (x.severity === "error" || x.severity === "warning")).slice(0, 10);
    if (others.length) parts.push("", "## Other problems in the same build", ...others.map((x) => `- ${x.severity}: ${x.message}${x.file ? ` (${x.file}${x.line ? `:${x.line}` : ""})` : ""}`));
    // (the log where TeX met it, and for an error the log's end, where TeX stopped)
    const log = (await this.ev.onLog?.().catch(() => null))?.split("\n") ?? null;
    if (log) {
      const key = d.message.replace(/^.*?:\s*/, "").slice(0, 40);
      const at = key ? log.findIndex((l) => l.includes(key)) : -1;
      if (at >= 0) parts.push("", "## The log around it", "```", ...log.slice(Math.max(0, at - 10), at + 15), "```");
      if (d.severity === "error" && (at < 0 || at + 15 < log.length - 40)) parts.push("", "## The end of the log", "```", ...log.slice(-40), "```");
    }
    const text = parts.join("\n");
    try {
      await navigator.clipboard.writeText(text);
      this.msg(tr("panel.copied_paste_into_your"), false, true);
    } catch {
      this.msg(tr("panel.couldn_t_copy_clipboard"), true, true);
    }
  }

  /** The packages fetched so far: the first page's (since the opening began), and after it a burst's (one note in the corner). */
  private loadDone = -1;
  private tally = new Tally();
  private burst = new Tally();

  /**
   * Reading the project, before the packages: what is happening (the
   * download from Overleaf, each file unpacked, each figure handed to the
   * engine), the file in hand and how far, so the first seconds read as work.
   * (said as often as the host says it: the sheet's line draws it calmly, sheetline.ts)
   */
  reading(r: { h: string; detail?: string; done?: number; total?: number; pct?: number }): void {
    if (this.last || this.pkgBusy || this.loadDone >= 0) return;
    const pct = r.pct ?? (r.total ? Math.round((100 * (r.done ?? 0)) / r.total) : undefined);
    const count = r.total ? tr("panel.step_of", { i: r.done ?? 0, n: r.total }) : "";
    this.step(r.h, pct, [r.detail, count].filter(Boolean).join(" · "));
  }

  packages(p: PackageState): void {
    const done = p.done?.length ?? 0;
    // (the time any package was on its way, and what came: the timing popover's Downloads)
    const now = performance.now(), d = this.downloads;
    if (p.loading.length && d.since === undefined) d.since = now;
    else if (!p.loading.length && d.since !== undefined) (d.ms += now - d.since), (d.since = undefined);
    (d.n = done), (d.bytes = p.bytes ?? 0);
    this.loadDone = done;
    // (before the first page, or a rebuild's or another document's opening: the sheet's step.
    // One shape all through, "12 fetched · 2.8 MB · l3kernel": the count never back, the name
    // kept between two fetches (a cold open's packs come one after the other, 70 ms apart, and
    // the line had jumped between "pdfescape · 25 of 26" and "26 of 26" a dozen times a
    // second). The bar not known: a pack read asks for the next, the total is never known)
    if (this.firstPending()) {
      const f = this.tally.update({ done, bytes: p.bytes, loading: p.loading, missing: p.unavailable.length });
      if (!p.loading.length && !p.building) {
        // (done: the build's own state says the rest. Files not found are optional ones LaTeX
        // only checks for (amsart.cfg, …): the problems list them, and an error says when one was needed)
        this.pkgBusy = false;
        if (this.stopped()) return;
        // (between two downloads, the build not yet begun: still fetching, not typesetting;
        // nothing downloaded at all (all kept on this machine): the step as it is)
        if (this.typesetting) this.sayTypesetting();
        else if (f.done) this.step(this.words.steps[1], undefined, fetchedLine(f));
        return;
      }
      this.pkgBusy = true;
      // (typesetting under way asks for a package as it reads: its count under its step, not a step back to fetching and on again)
      if (p.loading.length && !this.typesetting) this.step(this.words.steps[1], undefined, fetchedLine(f));
      else (this.typesetting = true), this.sayTypesetting();
      return;
    }
    // (after it: one note while packages come, counted from the burst's first; a gap between
    // two fetches, the next asked for as the last arrives, is the same burst, the note kept up)
    if (p.failed?.length && !p.loading.length) {
      this.pkgNow = undefined;
      this.toastLine.reset();
      const f = p.failed[0];
      this.toast("pkgfail", { title: tr("panel.couldn_t_fetch", { name: f.name }), detail: tr("panel.phitex_will_try_again", { error: f.error }), pct: null, icon: "warning", err: true });
      return this.activity();
    }
    if (p.loading.length) {
      if (!this.pkgNow) this.burst.reset({ done, bytes: p.bytes });
      this.pkgNow = { fetched: this.burst.update({ done, bytes: p.bytes, loading: p.loading, missing: 0 }), source: p.source, quiet: 0 };
    } else if (this.pkgNow) {
      this.pkgNow.fetched = this.burst.update({ done, bytes: p.bytes, loading: [], missing: 0 });
      this.pkgNow.quiet ||= now;
    }
    this.activity();
  }

  /** Typesetting's detail, one shape: the page it is on (or the format made first), then the packages fetched for it. */
  private sayTypesetting(): void {
    const f = this.tally.now;
    const page = this.queued ? tr("panel.waiting_for_another_document_2") : this.making ? MAKING : this.streamed !== undefined ? tr("panel.page_2", { page: this.streamed + 1 }) : "";
    this.step(this.words.steps[2], undefined, [page, f.done ? fetchedLine(f, false) : ""].filter(Boolean).join(" · "));
  }

  /**
   * The first page's step `k` (0, 1, 2 of the words' steps), saying `text`
   * (the host's own phases: the CLI's build); nothing once a page is shown.
   */
  loadStep(k: number, text: string): void {
    if (this.last) return;
    // (pages shipped while it runs: the page reached said first)
    this.step(this.words.steps[k] ?? "", undefined, k === 2 && this.streamed !== undefined && !this.making ? tr("panel.page_3", { page: this.streamed + 1, text }) : text);
  }

  // ---- The first page's sheet: the opening playing on it, the step under it ----

  /** The opening on the sheet (null: none playing), and whether it has played out once. */
  private anim: Opening | null = null;
  private opened = false;
  private ending = false;
  /** The step the sheet says now (the status says it too). */
  private stepNow = "";
  /** The zoom the opening set (the whole page, so the page that arrives keeps the sheet's height), until the user zooms. */
  private zoomNow: string | null = null;

  /** Before any page and no card: the sheet is (or now goes) up. */
  private firstPending(): boolean {
    return this.reopen || (!this.last && this.viewer.pages === 0 && this.$("#empty").hidden === true);
  }

  /** The sheet's step: what, how far (undefined: not known), and the detail; the sheet put up first if it isn't. */
  /** This opening's typesetting has begun (the build running, or pages shipped): a later fetch said under it. */
  private typesetting = false;

  /** The "Did you know" under the opening: one hint a few seconds, from 2 s into a first build, gone with the sheet. */
  private hintTimer: ReturnType<typeof setTimeout> | undefined;
  private hintAt = Math.floor(Math.random() * 1000);
  private hints(on: boolean): void {
    const el = this.$("#hint");
    if (!on) return void (clearTimeout(this.hintTimer), (this.hintTimer = undefined), (el.hidden = true));
    if (this.hintTimer) return;
    const list = hintsFor(this.kind);
    const show = () => {
      const text = list[this.hintAt++ % list.length];
      // (an opening that says the steps itself says this too)
      if (this.anim?.hint) this.anim.hint(text);
      else keyed(el, text, tr("panel.did_you_know")), (el.hidden = false);
      this.hintTimer = setTimeout(show, 7000);
    };
    this.hintTimer = setTimeout(show, 2000);
  }

  /**
   * The sheet's step, said; `raise`: a build's step (the sheet put up if it isn't), else said
   * only (the panel shown, nothing built yet). Every writer says it here, and the line
   * (sheetline.ts) draws it calmly: at most four times a second, the latest, and the step
   * forward only (the project, the packages, typesetting) until the opening begins again.
   */
  private step(what: string, pct: number | undefined, detail = "", raise = true): void {
    if (!this.firstPending()) return;
    if (raise) this.asked = true;
    // (the panel shown before any build's step: a first word, never ahead of one said)
    const k = !raise ? 0 : what === this.words.steps[2] ? 2 : what === this.words.steps[1] ? 1 : 0;
    if (!this.line.say(k, { what, pct, detail })) return;
    this.walkTo(what);
    if (raise) this.sheetUp();
    // (the hints with the sheet: none while a first open waits to put it up)
    if (this.anim) this.hints(true);
  }

  /**
   * A build's step has been said for this opening (or a Rebuild asked for it): no page is ready, so
   * the sheet goes up, its opening playing, as soon as it can, a panel shown only later included.
   */
  private asked = false;

  /** The line said now (the step, the bar, the detail): an opening put up later says it too. */
  private lineNow: Said | undefined;
  private drawLine(s: Said): void {
    if (!this.firstPending()) return;
    this.lineNow = s;
    const el = this.$("#opening");
    this.stepNow = s.what;
    el.querySelector(".what")!.textContent = s.what;
    el.querySelector(".detail")!.textContent = s.detail;
    const track = el.querySelector<HTMLElement>(".track")!;
    track.classList.toggle("unknown", s.pct === undefined);
    track.querySelector("i")!.style.width = s.pct === undefined ? "" : `${s.pct}%`;
    this.anim?.step?.(s.what, s.pct, s.detail);
    this.renderStatus();
  }
  private line = new SheetLine((s) => this.drawLine(s));

  /**
   * The sheet up, the opening playing on it (once per panel: a later rebuild has pages),
   * at a build's step; `now`: a Rebuild asked for. Put up once the stage is laid out, at the
   * page's own place and size (before, it could come up at 0 x 0 in the corner).
   */
  private sheetUp(now = false): void {
    if (this.opened || this.anim || !this.wasShown) return;
    const st = this.$("#stage");
    if (st.clientWidth < 40 || st.clientHeight < 40) return void requestAnimationFrame(() => this.firstPending() && this.sheetUp(now));
    const el = this.$("#opening");
    el.hidden = false;
    el.classList.remove("in");
    this.win.classList.add("sheet-up");
    // (placed at the page's box at once: the sheet's transition (print.ts .opening) is for
    // its dive into the page and for the stage's resizing; from the hidden sheet's 0 x 0 at
    // the corner it grew the sheet across the stage as the opening began)
    el.style.transition = "none";
    this.fitSheet();
    void el.offsetWidth;
    el.style.transition = "";
    const dark = this.sheetDark();
    const sheet = el.querySelector<HTMLElement>(".sheet")!;
    // (the first opening ever is PhiTeX's: kept with the tips seen, the host's too)
    const first = !this.seenIds.has("opening");
    // (no page to show, a build running: the looks chosen play, whether this document was
    // built here before or not; a document whose pages are ready shows them, no sheet: the
    // sheet goes up only at a build's own step, and a page within 400 ms takes it down at once)
    this.playOn(sheet, this.look, first, dark);
    this.hints(true);
  }

  /** The opening for `look` played on `sheet`, in place of one playing there. */
  private playOn(sheet: HTMLElement, look: OpeningLook, first: boolean, dark: boolean): void {
    this.anim?.stop();
    const art = document.createElement("div");
    art.className = "art";
    sheet.replaceChildren(art);
    this.fitSheet();
    const { id, anim } = play(look, first, this.lastLook, sheet, dark, this.docShown());
    this.anim = anim;
    if (id !== "off") (this.lastLook = id), this.seen(["opening"]);
    // (one that says the steps itself: the sheet's own not shown)
    this.$("#opening").classList.toggle("owns", !!anim.step);
    // (and the step the sheet says now, a rebuild's first: the watch says no other)
    if (anim.step) anim.step(this.stepNow || this.firstStep(), this.lineNow?.pct, this.lineNow?.detail ?? "");
    this.animSince = performance.now();
  }

  /** This document's key among the built ones: the page's address (the project, the watch's document) and the main file, hashed (FNV-1a). */
  private builtKey(): string {
    const loc = this.win.ownerDocument.defaultView?.location;
    const s = `${loc?.host ?? ""}${loc?.pathname ?? ""}|${this.mainFiles.main ?? this.doc ?? ""}`;
    let h = 0x811c9dc5;
    for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193);
    return (h >>> 0).toString(36);
  }

  /** The pages are dark (Dark PDF): an opening's sheet is too. */
  private sheetDark(): boolean {
    return this.win.classList.contains("dark-pdf") || (this.win.classList.contains("docked") && this.win.classList.contains("pdf-dark"));
  }

  /** When the opening began: a page there within 400 ms (a project already built) is shown at once, no opening. */
  private animSince = 0;

  /**
   * The sheet as the first page will be: the page's own box at the user's zoom, where the viewer
   * puts page 1, so the page that comes is under it at the hand-off, nothing jumping (an A4 sheet
   * fitted whole, a Letter page at Page width after it: 562 px to 614, the zoom label from 100% to
   * 42% and 68% as the opening's own zoom came and went). Cut to the part in view (the stage's
   * client box, measured by getBoundingClientRect: beside the contents' or the files' column, its
   * scrollbar out), so an opening centred on the sheet is centred in what is seen and never cut.
   * The stage's offsetLeft and offsetTop were its .stagebox's, which the columns move: the sheet
   * sat the column's width left of the pages, partly under it.
   */
  private fitSheet(): void {
    const el = this.$("#opening");
    if (el.hidden || this.ending) return;
    const st = this.$("#stage"), s = st.getBoundingClientRect(), b = this.$(".body").getBoundingClientRect();
    const view = { x: s.left - b.left + st.clientLeft, y: s.top - b.top + st.clientTop, w: st.clientWidth, h: st.clientHeight };
    const put = (x: number, y: number, w: number, h: number) => {
      // (the part of that box in view)
      const x0 = Math.max(x, view.x), y0 = Math.max(y, view.y), x1 = Math.min(x + w, view.x + view.w), y1 = Math.min(y + h, view.y + view.h);
      const sw = Math.max(1, x1 - x0), sh = Math.max(1, y1 - y0);
      Object.assign(el.style, { left: `${x0}px`, top: `${y0}px`, width: `${sw}px`, height: `${sh}px` });
      // (the openings drawn for a page's shape: in the largest page-shaped box the part in view holds,
      // centred; a page wider than its part in view (Page width, a tall page) cut them off at the bottom)
      // (the box itself is CSS's (print.ts, --phx-fw/--phx-fh), of the sheet's size: it follows the sheet as it moves)
      el.querySelector<HTMLElement>(".sheet")?.style.setProperty("--phx-tall", String(h / Math.max(1, w)));
    };
    // (page 1 laid out already (its size told before its drawing): its own box, where enough of it is in view;
    // a Rebuild's over pages read further down has it out of view: then where it would be at the top)
    const slot = this.$("#viewer").querySelector<HTMLElement>(".slot");
    if (slot && slot.offsetWidth > 40) {
      const r = slot.getBoundingClientRect(), x = r.left - b.left, y = r.top - b.top;
      const seen = Math.min(y + r.height, view.y + view.h) - Math.max(y, view.y);
      if (seen >= Math.min(200, view.h * 0.6)) return put(x, y, r.width, r.height);
    }
    const real = (v: number | undefined, or: number) => (v !== undefined && Number.isFinite(v) && v > 0 ? v : or);
    const pw = real(this.last?.w, 595), ph = real(this.last?.h, 842);
    const w = this.scale() * pw * (96 / 72), h = (w * ph) / pw;
    // (the "unofficial" byline seen at once, never over the opening: in the margin beside the sheet
    // where it has room, else in a strip kept under the sheet)
    const by = this.bylineRoom((view.w - Math.min(w, view.w)) / 2);
    if (by === "tight") view.h = Math.max(1, view.h - 34);
    put(view.x + (view.w - w) / 2, view.y + 12, w, h);
  }

  /**
   * Where the byline (Overleaf's pane: "Unofficial PhiTeX extension · experimental") goes, given
   * the margin beside the pages: in it, where it fits; else "tight": under the opening's sheet
   * while it plays, then faded once the pages are in, back on a hover over its corner. Never over
   * a page or the opening (it covered Windows 98's Start button and a short pane's page bottom).
   */
  private bylineRoom(margin: number): "gutter" | "tight" | "none" {
    const b = this.$("#byline");
    if (!b.offsetParent) return "none";
    const fits = margin >= b.offsetWidth + 20;
    this.win.classList.toggle("byline-tight", !fits);
    return fits ? "gutter" : "tight";
  }

  /** The byline's room beside the pages as they are laid out now. */
  private bylinePlace(): void {
    const st = this.$("#stage").getBoundingClientRect(), slot = this.$("#viewer").querySelector<HTMLElement>(".slot");
    if (!slot || this.anim) return;
    this.bylineRoom(slot.getBoundingClientRect().left - st.left);
  }

  /**
   * The first page is in: the sheet eases to the page's box (its height
   * kept, the zoom being the whole page: only its width changes), the logo
   * settles and dives into the page beneath, and the sheet is gone.
   */
  private sheetDown(): void {
    // (the first pages in with no sheet up, a document ready when the tab
    // opened (no opening plays then): opened all the same, and the tips not
    // seen yet offered as after an opening. A first visit to a document
    // built at once offered none)
    if (!this.anim && !this.opened && !this.reopen) {
      this.opened = true;
      setTimeout(() => this.tips("unseen"), 600);
      return;
    }
    if (!this.anim || this.ending) return;
    if (performance.now() - this.animSince < 400) return this.stopSheet();
    this.ending = true;
    this.win.classList.remove("reopening");
    const el = this.$("#opening");
    // (each frame until it is gone: the page moves under it when the contents' column comes in meanwhile, the first outline)
    const follow = () => {
      if (!this.ending) return;
      const slot = this.$("#viewer").querySelector<HTMLElement>(".slot");
      if (slot) {
        const r = slot.getBoundingClientRect(), b = this.$(".body").getBoundingClientRect();
        Object.assign(el.style, { left: `${r.left - b.left}px`, top: `${r.top - b.top}px`, width: `${r.width}px`, height: `${r.height}px` });
      }
      requestAnimationFrame(follow);
    };
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return this.stopSheet();
    requestAnimationFrame(() => {
      follow();
      el.classList.add("in");
    });
    // (the dive at once, whatever the opening's act; gone 650 ms on (the longest, a window
    // maximized, 1.3 s), and at most 1.6 s on even where frames stall, a tab in the
    // background: never left over the pages)
    // (each its own sheet's: a later opening's sheet, up meanwhile, is never closed by this one's)
    const a = this.anim;
    const stop = () => this.anim === a && this.stopSheet();
    // (the first page as drawn, for an exit that becomes it: Bad Apple's morph. The sheet goes
    // down when the pages are laid out, before the first is drawn: the exit waits for its
    // canvas, else Bad Apple's frames melted into blank paper; at most 800 ms, a page that
    // never comes (an error before any page) ends it without one)
    const viewer = this.$("#viewer");
    let exited = false;
    const exit = () => {
      if (exited || this.anim !== a) return;
      exited = true;
      mo.disconnect();
      void a.done(viewer.querySelector<HTMLCanvasElement>(".slot canvas") ?? undefined).then(stop);
      setTimeout(stop, 1600);
    };
    const mo = new MutationObserver(() => viewer.querySelector(".slot canvas") && exit());
    if (viewer.querySelector(".slot canvas")) exit();
    else mo.observe(viewer, { childList: true, subtree: true }), setTimeout(exit, 800);
  }

  /** The sheet gone (played out, or a card in its place). */
  private stopSheet(): void {
    this.hints(false);
    const was = !!this.anim;
    this.anim?.stop();
    this.anim = null;
    this.ending = false;
    this.reopen = false;
    this.win.classList.remove("reopening");
    this.$("#opening").hidden = true;
    this.win.classList.remove("sheet-up");
    if (was) {
      this.opened = true;
      this.stepNow = "";
      this.renderStatus();
      setTimeout(() => this.tips("unseen"), 600);
    }
  }

  /** The zoom the user has from here: the opening's whole page made theirs (a gesture starts from it), the sheet's ease stopped. */
  private ownZoom(): void {
    if (!this.zoomNow) return;
    this.prefs.zoom = this.zoomNow;
    this.zoomNow = null;
  }

  // ---- The corner's note ----

  private toastKind = "";
  private toastTimer: ReturnType<typeof setTimeout> | undefined;

  /** A note in the corner, of `kind` (a later one replaces it), or that kind's gone (null). */
  private toast(kind: string, t: { title: string; detail?: string; pct: number | null | undefined; icon?: string; err?: boolean; ms?: number } | null): void {
    const el = this.$("#toast");
    if (!t) {
      if (this.toastKind !== kind) return;
      this.toastKind = "";
      el.classList.add("out");
      clearTimeout(this.toastTimer);
      this.toastTimer = setTimeout(() => !this.toastKind && (el.hidden = true), 300);
      return;
    }
    clearTimeout(this.toastTimer);
    this.toastKind = kind;
    el.className = `toast ${kind}${t.err ? " err" : ""}`;
    el.hidden = false;
    el.replaceChildren(html`<div class="t">${t.icon ? icon(t.icon, 16) : ""}<span></span></div><div class="d"></div>${t.pct === null ? "" : t.pct === undefined ? html`<div class="track unknown"><i></i></div>` : html`<div class="track"><i style="width:${t.pct}%"></i></div>`}`);
    el.querySelector(".t span")!.textContent = t.title;
    el.querySelector(".d")!.textContent = t.detail ?? "";
    if (t.ms) this.toastTimer = setTimeout(() => this.toast(kind, null), t.ms);
    // (an error stays until clicked away)
    el.title = t.err && !t.ms ? tr("panel.click_dismiss") : "";
    el.onclick = t.err && !t.ms ? () => this.toast(kind, null) : null;
  }

  /**
   * The last good page kept when a settled build shipped none (or not this
   * page): shown as it is, crisp, scrollable, selectable, its links live (a
   * ready page is never dimmed), under a strip saying it is the last
   * complete render and why. While a build runs, or a rebuild's opening is
   * up, no strip: the status says what runs, and the build's end says
   * whether a page came (no timer: typing through `{` says it once the
   * build settles without one).
   */
  private stale(s: Status): void {
    const stage = this.$("#stage");
    const gone = (s.pages === 0 || this.at >= s.pages) && !!this.last && !this.reopen && !this.buildSince;
    stage.classList.toggle("stale", gone);
    if (!gone) return;
    this.placeStrips();
    // (the cause first, in red when it is an error; the pages' being the last complete render after it)
    const ds = s.diagnostics ?? [];
    const why = ds.find((d) => d.severity === "error" && d.code !== "no-pages") ?? ds.find((d) => d.severity !== "info" && d.code !== "no-pages");
    const b = this.$("#banner");
    b.classList.toggle("err", why?.severity === "error");
    b.textContent = why ? tr("panel.why_showing_last_complete", { why: `${why.message}${why.line ? ` (${why.file}:${why.line})` : ""}` }) : tr("panel.this_build_produced_no");
  }

  /**
   * The connection to the engine lost (`up` false: the watch stopped or
   * exited, the socket closed, the core trapped) or back. Lost: the last
   * pages dimmed under a strip saying so and why, until the user takes it
   * in (Dismiss, Esc, or a click on the pages, which does nothing else);
   * then crisp and usable, the strip still there while the outage lasts,
   * and not dimmed again for it. Back before that: undimmed by itself, the
   * strip gone. (A watch restarted for a new version looks the same here
   * as one that stopped: the tab learns which only once it joins again.)
   */
  connection(up: boolean, why?: string): void {
    const was = this.offline;
    this.offline = !up;
    this.renderStatus();
    const stage = this.$("#stage");
    if (up) {
      stage.classList.remove("offline", "unacked");
      return;
    }
    const text = `${why ? sentence(why) : tr("panel.lost_connection_phitex_s")} ${tr("panel.pages_from_last_build")}`;
    this.placeStrips();
    this.$("#gonewhy").textContent = text;
    stage.classList.add("offline");
    // (a new outage dims; told again during the same one, as it stays taken in)
    if (!was) stage.classList.add("unacked");
  }

  /** The lost connection taken in (Dismiss, Esc, a click on the dimmed pages): the pages undimmed and usable, the strip kept. */
  private dismissOffline(): void {
    if (!this.offline) return;
    this.$("#stage").classList.remove("unacked");
  }

  private offline = false;

  /** The strips over the pages (engine lost, stale, approximate) clear of the pages' scrollbar, whatever its width. */
  private placeStrips(): void {
    const v = this.$("#stage");
    this.$("#strips").style.right = `${Math.max(0, v.offsetWidth - v.clientWidth)}px`;
  }

  /** Follow what the panel shows (a host toolbar's controls). */
  onState(cb: (s: ViewState) => void): void {
    this.listeners.push(cb);
    cb(this.state());
  }

  private state(): ViewState {
    return {
      page: this.at,
      pages: this.lastStatus?.pages ?? 0,
      zoom: this.zoomNow ?? this.prefs.zoom,
      debug: this.debugOn,
      level: this.chip.level,
      chip: this.chip.text,
      chipTitle: this.chip.title,
      speed: this.speed,
      settings: !this.$("#settings").hidden,
      // (the badge counts what needs a look: info is listed, not counted)
      diagCount: this.lastStatus?.diagnostics?.filter((d) => d.severity !== "info").length ?? 0,
      diagWorst: this.lastStatus?.diagnostics?.[0]?.severity ?? "",
      percent: this.percent(),
      status: { ...this.statusNow },
      timing: { summary: this.lat?.summary ?? "", parts: this.timingParts(), message: this.msgText },
    };
  }

    /**
   * The zoom's percentage as a host's toolbar shows it: while the opening plays, one value, the
   * first the laid-out stage gives (it read 100% → 42% → 68% as the pane was laid out and the
   * sheet fitted); the pages' own once they are in.
   */
  private pctHeld: number | null = null;
  private percent(): number {
    const now = Math.round(this.scale() * 100);
    if (!this.anim) return (this.pctHeld = null), now;
    if (this.pctHeld === null && this.stageSize) this.pctHeld = now;
    return this.pctHeld ?? now;
  }

  private emit(): void {
    const s = this.state();
    for (const f of this.listeners) f(s);
  }

  /**
   * The zoom, 1 being 100% (a PDF point at 96/72 CSS pixels). Fit is the
   * page's width, as Overleaf's viewer fits it: (clientWidth − 40) / the
   * page's width, 40 being its scrollbar's padding; the whole page, its
   * height in the stage's (12 px above and below) too.
   */
    /** Device pixels per PDF point at the current zoom: the size pages are drawn at. */
  /** The part of page `k` on screen (the viewer's `view`): what a zoomed-in page is drawn sharp around. */
  pageView(k: number): [number, number, number, number] | null {
    return this.viewer?.view(k) ?? null;
  }

  pixelsPerPoint(): number {
    return (96 / 72) * this.scale() * (window.devicePixelRatio || 1);
  }

  /** The stage's client size, kept by its ResizeObserver (null until it is first laid out). */
  private stageSize: { w: number; h: number } | null = null;
  private scale(): number {
    const z = zoomOf(this.zoomNow ?? this.prefs.zoom);
    if (z !== "fit" && z !== "page") return Number(z);
    const st = (this.stageSize ??= { w: this.$("#stage").clientWidth, h: this.$("#stage").clientHeight });
    // (sizes that are sizes only: a page of no width yet, a stage not laid out, made Fit's scale
    // Infinity or NaN, and a zoom from it NaN; then A4 and the least room)
    const real = (v: number | undefined, or: number) => (v !== undefined && Number.isFinite(v) && v > 0 ? v : or);
    const pw = real(this.last?.w, 595), ph = real(this.last?.h, 842);
    const width = Math.max(real(st.w, 0) - 40, 200) / (pw * (96 / 72));
    const s = z === "fit" ? width : Math.min(width, Math.max(real(st.h, 0) - 24, 100) / (ph * (96 / 72)));
    return Math.min(8, Math.max(0.25, s));
  }

    goPage(k: number): void {
    this.viewer.goTo(k);
  }

  /** One zoom step in or out, from where it is (as Overleaf's − +). */
  zoomStep(dir: 1 | -1): void {
    const steps = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4, 6, 8];
    const now = this.scale();
    const next = dir > 0 ? steps.find((z) => z > now + 0.01) : [...steps].reverse().find((z) => z < now - 0.01);
    this.zoomTo(String(next ?? now));
  }

  /** The contents beside the pages (PanelOptions.outline). */
  private contents?: Outline;

  /** Whether the contents are shown: the session asks for the outline after a build only then. */
  outlineWanted(): boolean {
    return !!this.contents && this.win.classList.contains("side-on");
  }

  /** The session's citation lookup (PreviewSink.citesBy: the engine's `cites` op), the viewer's for its citation cards. */
  private citesAsk?: (k: number, x: number, y: number) => Promise<CiteAnswer[] | null>;
  citesBy(ask: (k: number, x: number, y: number) => Promise<CiteAnswer[] | null>): void {
    this.citesAsk = ask;
  }

  /** The session's drawing of part of a page at a zoom of its own (PreviewSink.zoomBy), for a link's window zoomed in. */
  private zoomAsk?: (k: number, scale: number, view: [number, number, number, number]) => Promise<PageImage | null>;
  zoomBy(ask: (k: number, scale: number, view: [number, number, number, number]) => Promise<PageImage | null>): void {
    this.zoomAsk = ask;
  }

  /** The document's outline (its PDF's bookmarks, else its .toc's entries), from the host after each build. */
  outline(items: Entry[]): void {
    this.contents?.set(items);
    this.contentsAt();
    this.noOutline(!items.length);
  }

  /** No outline (none yet, or a PDF without one): the column hidden, the menu's Contents saying so. */
  private noOutline(none: boolean): void {
    const was = this.win.classList.contains("side-empty");
    this.win.classList.toggle("side-empty", none);
    // (the column came or went: a fitted page takes the width it leaves)
    if (was !== none && this.win.classList.contains("side-on") && this.prefs.zoom === "fit") this.redraw();
    const label = this.$("#x-contents").querySelector("span:not(.sub)");
    if (label) label.textContent = none ? tr("panel.contents_none") : tr("panel.contents");
    this.$("#x-contents").title = none ? tr("panel.document_has_no_sections") : "";
  }

  /** The contents shown or hidden, the user's choice: kept (this browser's, and the host's with the panel's prefs). */
  side(on = !this.win.classList.contains("side-on")): void {
    if (!this.contents) return;
    this.sideWant = on;
    this.sideOn(on);
    // (the outline is asked for only while it is shown: opened, now)
    if (on) this.ev.onContents?.();
    try {
      localStorage.setItem("phitex.side", on ? "1" : "0");
    } catch {
      /* (no storage: not remembered) */
    }
    if (this.prefs.side !== on) (this.prefs.side = on), this.save();
    if (this.prefs.zoom === "fit") this.redraw();
  }

  /**
   * The contents as the user wants them (true until they close them). Shown so beside the
   * pages; in a narrow panel, where the column is a drawer over the pages, they start closed
   * and open only when the user opens them: never by themselves, the panel narrowed or loaded.
   */
  private sideWant = true;
  private drawer: boolean | null = null;
  private sideFit(): void {
    if (!this.contents) return;
    const drawer = this.win.clientWidth > 0 && this.win.clientWidth <= 560;
    if (drawer === this.drawer) return;
    const was = this.drawer;
    this.drawer = drawer;
    // (into the drawer: closed; out of it: as the user left them)
    if (drawer) this.sideOn(false);
    else if (was !== null || this.win.classList.contains("side-on") !== this.sideWant) this.sideOn(this.sideWant);
    // (shown again (out of the drawer): its outline asked for; at the start, the host asks with its first pages)
    if (this.sideWant && !drawer && was !== null) this.ev.onContents?.();
    if (this.prefs.zoom === "fit") this.redraw();
  }

  /** The contents' heading at the view's top: its page, and how far down it (points; a third of a line's slack). */
  private contentsAt(): void {
    if (!this.contents) return;
    const k = this.at, slot = this.$("#viewer").querySelector<HTMLElement>(`.slot[data-k="${k}"]`);
    let top = 0;
    if (slot) {
      const r = slot.getBoundingClientRect(), v = this.$("#stage").getBoundingClientRect();
      top = Math.max(0, ((v.top + 24 - r.top) / Math.max(1, r.height)) * this.viewer.pageSize().h);
    }
    this.contents.at(k, top);
  }

  /** The column's class and the bar's button pressed with it. */
  private sideOn(on: boolean): void {
    this.win.classList.toggle("side-on", on);
    this.$("#b-side").setAttribute("aria-pressed", String(on));
  }

  /**
   * A column of the host's own at the pages' left (a folder watch's Files,
   * files.ts): its style and element put in the panel, a button for it at
   * the bar's start. The returned `shown(on)` shows or hides it, the pages
   * fitted again to the width it leaves.
   */
  hostColumn(css: string, el: HTMLElement, button: HTMLButtonElement): (on: boolean) => void {
    const style = document.createElement("style");
    style.textContent = css;
    this.root.prepend(style);
    this.win.classList.add("has-side");
    this.$(".body").prepend(el);
    this.$("#b-side").before(button);
    this.grip(el, "phitex.files.w");
    return (on) => {
      el.hidden = !on;
      button.setAttribute("aria-pressed", String(on));
      if (this.prefs.zoom === "fit") this.redraw();
    };
  }

  /**
   * A column beside the pages (the contents, a folder watch's Files) made resizable: a handle on
   * its inner edge, dragged (a col-resize cursor, a line on hover), ← and → when it has the focus,
   * a double-click back to the column's own width. From 160 px to half the panel; the width kept
   * in this browser under `key`. The pages fitted to the width left as it moves (the stage's
   * ResizeObserver refits the opening's sheet with it).
   */
  private grip(col: HTMLElement, key: string): void {
    const g = document.createElement("div");
    g.className = "grip";
    g.tabIndex = 0;
    g.title = tr("panel.drag_resize_double_click");
    g.setAttribute("role", "separator");
    g.setAttribute("aria-orientation", "vertical");
    g.setAttribute("aria-label", tr("panel.resize_column", { name: col.getAttribute("aria-label") ?? tr("panel.column") }));
    const body = this.$(".body");
    body.append(g);
    const MIN = 160;
    const max = () => Math.max(MIN, Math.floor(this.win.clientWidth / 2));
    // (the pages laid out again by the stage's observer (fitPages), once a frame; during a drag, not at all)
    const refit = () => this.fitPages();
    const set = (w: number | null, keep = true) => {
      if (w === null) col.style.removeProperty("width");
      else col.style.width = `${Math.round(Math.min(max(), Math.max(MIN, w)))}px`;
      g.setAttribute("aria-valuenow", String(col.offsetWidth));
      if (keep)
        try {
          if (w === null) localStorage.removeItem(key);
          else localStorage.setItem(key, String(parseInt(col.style.width)));
        } catch {
          /* (not kept) */
        }
      place();
      refit();
    };
    // (on the column's edge wherever the column is: beside the pages, or over them, a narrow panel's drawer)
    const place = () => {
      const on = col.offsetWidth > 0 && getComputedStyle(col).display !== "none";
      g.hidden = !on;
      if (!on) return;
      // (a panel made narrower: the column kept to half of it, the width asked for kept)
      if (parseInt(col.style.width) > max()) col.style.width = `${max()}px`;
      const c = col.getBoundingClientRect(), b = body.getBoundingClientRect();
      g.style.left = `${c.right - b.left}px`;
      g.style.top = `${c.top - b.top}px`;
      g.style.height = `${c.height}px`;
      g.setAttribute("aria-valuemin", String(MIN));
      g.setAttribute("aria-valuemax", String(max()));
    };
    new ResizeObserver(place).observe(col);
    new ResizeObserver(place).observe(body);
    try {
      const kept = Number(localStorage.getItem(key));
      if (kept > 0) col.style.width = `${Math.max(MIN, kept)}px`;
    } catch {
      /* (the column's own width) */
    }
    g.onpointerdown = (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      g.setPointerCapture(e.pointerId);
      g.classList.add("drag");
      this.win.classList.add("resizing");
      const x0 = e.clientX, w0 = col.offsetWidth;
      // (while it moves: the column's width and the pages scaled as a picture, by CSS, once a frame; laid out
      // and drawn again once, at its end (a 113-page deck laid out and drawn again at every move crawled))
      const st = this.$("#stage"), view = this.$("#viewer");
      this.colDrag = { w0: st.clientWidth };
      let want = w0, frame = 0;
      const apply = () => {
        frame = 0;
        set(want, false);
        if (this.prefs.zoom !== "fit" || !this.colDrag) return;
        const k = Math.max(0.05, (st.clientWidth - 40) / Math.max(1, this.colDrag.w0 - 40));
        view.style.transformOrigin = `50% ${st.scrollTop}px`;
        view.style.transform = `scale(${k.toFixed(4)})`;
      };
      g.onpointermove = (m) => ((want = w0 + m.clientX - x0), frame || (frame = requestAnimationFrame(apply)));
      g.onpointerup = g.onpointercancel = () => {
        g.onpointermove = g.onpointerup = g.onpointercancel = null;
        cancelAnimationFrame(frame);
        g.classList.remove("drag");
        this.win.classList.remove("resizing");
        set(want);
        view.style.transform = view.style.transformOrigin = "";
        this.colDrag = null;
        this.stageSize = null;
        this.redraw();
      };
    };
    g.ondblclick = () => set(null);
    g.onkeydown = (e) => {
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
      e.preventDefault();
      e.stopPropagation();
      set(col.offsetWidth + (e.key === "ArrowRight" ? 1 : -1) * (e.shiftKey ? 64 : 16));
    };
  }

  /** Keys of the host's own, listed after the viewer's in the keys' help (`?`). */
  addKeys(rows: [string, string][]): void {
    const t = this.$("#keyhelp table");
    if (t) t.append(...rows.map(([k, w]) => html`<tr><td><kbd>${k}</kbd></td><td>${w}</td></tr>`));
  }

  /** A button of the host's in the bar, before find (the CLI's own). */
  headerButton(label: string, title: string, onclick: (b: HTMLButtonElement) => void): HTMLButtonElement {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "ib wide";
    b.title = title;
    b.textContent = label;
    b.onclick = () => onclick(b);
    this.$("#b-find").before(b);
    return b;
  }

  /** The contents and the keys, as the host asked (PanelOptions). */
  /** The tips shown by themselves (PanelOptions.tips). */
  private autoTips = true;

  private extras(opts: PanelOptions): void {
    this.autoTips = opts.tips !== false;
    if (opts.header) this.win.classList.add("own-header");
    this.findAndZoom(!!opts.keys);
    if (opts.outline) {
      this.win.classList.add("has-side");
      this.contents = new Outline(this.$("#side"), { goToPlace: (k, top) => this.viewer.goToPlace(k, top) });
      try {
        this.sideWant = localStorage.getItem("phitex.side") !== "0";
      } catch {
        /* (shown) */
      }
      this.sideOn(false);
      this.sideFit();
      new ResizeObserver(() => this.sideFit()).observe(this.win);
      // (no outline until one arrives: no empty column while the first build runs)
      this.noOutline(true);
      this.grip(this.$("#side"), "phitex.side.w");
    }
    // (the keys: the whole page's where the host gives them (the watch, VS Code), else the panel's
    // own, once it has the focus: a click on the pages gives it (Overleaf, its editor's keys its own))
    const keysOn: Window | HTMLElement = opts.keys ? window : this.host;
    if (!opts.keys) this.$("#stage").tabIndex = -1;
    const help = this.$("#keyhelp");
    const extra: [string, string][] = [["e / F8", tr("panel.go_next_error_or")], ["Shift+E / Shift+F8", tr("panel.go_previous_error_or")], ...(opts.outline ? ([["t", tr("panel.show_or_hide_table")]] as [string, string][]) : [])];
    help.replaceChildren(html`<header>${tr("panel.keyboard_shortcuts")}<span class="grow"></span><button type="button" class="ib" data-close aria-label="${tr("panel.close")}">${icon("close")}</button></header><table>${[...KEYS, ...extra].map(([k, w]) => html`<tr><td><kbd>${k}</kbd></td><td>${w}</td></tr>`)}</table>`);
    // (the problems' and the contents' keys first: Esc closes the list before anything else)
    keysOn.addEventListener(
      "keydown",
      (e: Event) => {
        if (!(e instanceof KeyboardEvent) || e.ctrlKey || e.altKey || e.metaKey || typing(e)) return;
        // (Changes' popover open: Esc is its own (a first end let go, the picker or the settings closed, then off);
        // a menu open (a change's, a note's, on the pages): the menu's, the topmost thing open)
        if (e.key === "Escape" && (this.changes?.open || menuOpen())) return;
        if (e.key === "Escape" && (this.escapeProblems() || this.unmark())) {
          /* (the list closed, else the highlights cleared) */
        } else if (e.key === "e" || e.key === "E" || e.key === "F8") this.problemStep(e.shiftKey ? -1 : 1);
        else if (e.key === "t" && this.contents) this.side();
        else return;
        e.preventDefault();
        e.stopImmediatePropagation();
      },
      { capture: true },
    );
    const stage = this.$("#stage");
    const pageH = () => {
      return (this.last?.h ?? 792) * (96 / 72);
    };
    const panel = this;
    bindKeys(keysOn, {
      get pages() {
        return panel.viewer.pages;
      },
      get page() {
        return panel.viewer.page;
      },
      goTo: (k) => this.viewer.goTo(k),
      turn: (n) => this.viewer.turn(n),
      scroller: stage,
      zoom: (f) => this.zoomTo(String(Math.min(5, Math.max(0.25, this.scale() * f)))),
      zoomBy: (f, ease) => {
        // (at the pointer over the pages, else the view's centre; the place kept is the gesture's first)
        const [x, y] = zoomAnchor(stage.getBoundingClientRect(), this.pointer);
        this.zoomAt(f, x, y, ease);
      },
      scrollBy: (dx, dy) => {
        // (while a zoom runs, the gesture's: its frames keep a place, see zoomScroll)
        if (this.gesture) return this.zoomScroll(this.gesture, dx, dy, false), [dx, dy];
        const moved = (d: number, was: number, max: number) => (was + d < 0 ? -was : was + d > max ? max - was : d);
        const mx = moved(dx, stage.scrollLeft, stage.scrollWidth - stage.clientWidth);
        const my = moved(dy, stage.scrollTop, stage.scrollHeight - stage.clientHeight);
        if (mx) stage.scrollLeft += mx;
        if (my) stage.scrollTop += my;
        return [Math.round(mx), Math.round(my)];
      },
      turnTop: (n, from) => this.viewer.turnTop(n, from) ?? from,
      fitWidth: () => this.zoomTo("fit"),
      fitPage: () => this.zoomTo(String(Math.max(0.2, Math.min((stage.clientHeight - 24) / pageH(), this.scale())))),
      help: (show) => {
        help.hidden = !show;
      },
    });
  }

  /** The problems last closed by hand (not opened by themselves again until they change), and those listed. */
  private dismissed = "";
  private shownKey = "";

  private problemsKey(): string {
    return JSON.stringify((this.lastStatus?.diagnostics ?? []).map((d) => [d.severity, d.message, d.file, d.line]));
  }

  /** The kinds of problem not shown (the filters): this document's (builtKey: the page's address and its main file), kept in this browser; another document's are its own. */
  private kindsOf: { key: string; hidden: Set<Kind> } | null = null;
  private get hiddenKinds(): Set<Kind> {
    const key = `phitex.kinds.hidden.${this.builtKey()}`;
    if (this.kindsOf?.key !== key) {
      let hidden = new Set<Kind>();
      try {
        const v: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
        if (Array.isArray(v)) hidden = new Set(v.filter((k): k is Kind => KINDS.some(([x]) => x === k)));
      } catch {
        /* (none kept: every kind shown) */
      }
      this.kindsOf = { key, hidden };
    }
    return this.kindsOf.hidden;
  }

  /** A kind's filter clicked: shown or hidden in this document, and kept for it. */
  private toggleKind(k: Kind): void {
    const hidden = this.hiddenKinds;
    if (!hidden.delete(k)) hidden.add(k);
    try {
      localStorage.setItem(this.kindsOf!.key, JSON.stringify([...hidden]));
    } catch {
      /* (this page's life only) */
    }
    if (this.lastStatus) this.status(this.lastStatus);
  }

  /** The problems' list opened or closed. */
  diagnostics(on = this.$("#logs").hidden === true): void {
    const was = !this.$("#logs").hidden;
    if (on && !(this.lastStatus?.diagnostics ?? []).length && !was) on = false;
    if (on) this.menu(null);
    this.$("#logs").hidden = !on;
    this.$("#b-probs").setAttribute("aria-expanded", String(on));
    this.win.classList.toggle("diags-open", on);
    if (was && !on) this.dismissed = this.problemsKey();
    if (was !== on) this.emit();
  }

  /** The keyboard shortcuts' help, from a host's own menu (Overleaf's ⋯). */
  keyHelp(): void {
    this.menu(null);
    this.$("#keyhelp").hidden = false;
  }

  /** The last build has errors or warnings (what the status names; notes alone are not). */
  /**
   * Whether the status names the build's errors ("2 errors · Undefined control sequence, main.tex:13",
   * "Stopped with 1 error"): its click then shows them. Warnings alone it does not name
   * ("First page · 22 s"): its click shows the timings it says, as with none (renderStatus's errs).
   */
  private statusNamesErrors(): boolean {
    return (this.lastStatus?.diagnostics ?? []).some((d) => d.severity === "error");
  }

  /** The timings, from the problems' foot or the ⋯ menu: under the status. */
  private timingsOpen(): void {
    this.diagnostics(false);
    if (this.$("#st").offsetParent) this.menu("#m-time");
    else this.timingAt(this.$(".bar"), true);
  }

  /** The next problem (e, F8) or the one before (Shift): its card in the list, its place on the pages, its source in the editor. */
  private problemStep(dir: 1 | -1): void {
    const all = (this.lastStatus?.diagnostics ?? []).filter((d) => d.severity === "error" || d.severity === "warning");
    if (!all.length) return;
    this.probAt = (this.probAt + dir + all.length) % all.length;
    if (this.$("#logs").hidden) this.diagnostics(true);
    const cards = [...this.$("#diags").querySelectorAll<HTMLElement>(".phx-card, .diag:not(.more)")];
    cards.forEach((c, i) => c.classList.toggle("at", i === this.probAt));
    cards[this.probAt]?.scrollIntoView({ block: "nearest" });
    this.problemGo(all[this.probAt]);
  }
  private probAt = -1;

  /** A problem's source (its line and column) in the editor, and its place on the pages marked. */
  private problemGo(d: Diagnostic): void {
    const p = d.problem;
    if (d.file && d.line) this.ev.onGoto(d.file, d.line, p?.col ?? undefined);
    if (p?.file && p.range)
      void this.placeOf(`${p.file}\0${p.range[0]}`).then((place) => {
        if (place) this.viewer.mark(place.k, [place.box]);
      });
  }

  /** Esc on the problems: the list closed; false when it wasn't open. */
  /** The pages' highlights cleared (Esc), find's included: whether there were any. */
  private unmark(): boolean {
    const had = this.viewer.unmark();
    if (had) this.hits = [];
    return had;
  }

  private escapeProblems(): boolean {
    if (this.$("#logs").hidden) return false;
    this.diagnostics(false);
    return true;
  }

  prev(): void {
    this.viewer.goTo(this.at - 1);
  }
  next(): void {
    this.viewer.goTo(this.at + 1);
  }
  clean(): void {
    this.again();
    this.ev.onClean();
  }

  pdf(): void {
    this.ev.onPdf();
  }

  zoomTo(z: string): void {
    // (the view's centre kept where it was on the pages: 150% from Fit showed the page's left margin, its text cut off at the right)
    const st = this.$("#stage");
    const cx = (st.scrollLeft + st.clientWidth / 2) / Math.max(1, st.scrollWidth), cy = (st.scrollTop + st.clientHeight / 2) / Math.max(1, st.scrollHeight);
    this.zoomNow = null;
    this.prefs.zoom = zoomOf(z);
    this.zoomShown();
    this.save();
    this.redraw();
    const keep = () => {
      st.scrollLeft = Math.max(0, cx * st.scrollWidth - st.clientWidth / 2);
      st.scrollTop = Math.max(0, cy * st.scrollHeight - st.clientHeight / 2);
    };
    keep();
    requestAnimationFrame(keep);
    this.emit();
  }

  /** The zoom menu at the zoom now: a zoom not on it (a pinch's) by its percentage. */
  private zoomShown(): void {
    const z = this.zoomNow ?? this.prefs.zoom;
    const named = ZOOMS.find(([v]) => v === z);
    this.$("#zl").textContent = named ? named[1] : `${Math.round(Number(z) * 100)}%`;
    // (the short form a narrow bar shows)
    this.$("#zs").textContent = z === "fit" ? tr("panel.fit") : z === "page" ? tr("panel.page") : `${Math.round(Number(z) * 100)}%`;
    this.root.querySelectorAll<HTMLElement>("#m-zoom [data-zoom]").forEach((b) => {
      const on = b.dataset.zoom === z;
      b.setAttribute("aria-checked", String(on));
      b.querySelector(".check")!.textContent = on ? "✓" : "";
    });
  }

    /**
   * A zoom gesture under way (Ctrl+wheel, a pinch): the zoom it started
   * at, the factor so far, the place under the pointer when it began
   * (client pixels, and on its page), and when it ends.
   */
  private gesture:
    | {
        from: number;
        f: number;
        goal: number;
        last: number;
        x: number;
        y: number;
        at: { k: number; fx: number; fy: number } | null;
        frame: number;
        end?: ReturnType<typeof setTimeout>;
        /** A scroll while it zooms, still to make: eased (a wheel's), and at the next frame (the keys', eased already). */
        sx: number;
        sy: number;
        ix: number;
        iy: number;
      }
    | undefined;

  /**
   * Zoom by `f` at the point (`px`, `py`) of the stage. Every event of a gesture moves its
   * one goal; one frame loop brings the zoom to it. `ease`: over a few frames (a wheel's
   * notches: the zoom follows the goal by the time passed, most of the way in 200 ms
   * whatever the frame rate, notches in a row one motion), else at the next frame (a
   * pinch's small steps, a high-resolution wheel's, already one a frame). A gesture's
   * events of both kinds (a wheel's notches and its smooth deltas, mixed in Chrome) share
   * the goal: the instant ones once cleared it while a notch's frame was pending, which
   * then eased toward undefined, the zoom NaN.
   */
  private zoomAt(f: number, px: number, py: number, ease = false): void {
    let g = this.gesture;
    if (!g) {
      const r = this.$("#stage").getBoundingClientRect();
      const x = r.left + px, y = r.top + py;
      g = this.gesture = { from: this.scale(), f: 1, goal: 1, last: 0, x, y, at: this.viewer.pointAt(x, y), frame: 0, sx: 0, sy: 0, ix: 0, iy: 0 };
    }
    if (Number.isFinite(f) && f > 0) g.goal = Math.min(8, Math.max(0.25, g.from * g.goal * f)) / g.from;
    if (!ease) g.f = g.goal;
    this.zoomRun(g);
    clearTimeout(g.end);
    g.end = setTimeout(() => this.zoomEnd(), 250);
  }

  /**
   * A scroll (pixels) while a zoom gesture runs, made in the gesture's frames: each frame
   * keeps the place under the pointer there (keepAt sets the scroll), which undid a scroll
   * made apart from it (the browser's smooth scroll of a wheel, a key's glide), the pages
   * not scrolling until the zoom rested. `ease`: eased as a browser's smooth scroll (a
   * wheel's notch); else all of it at the next frame (the keys', eased already).
   */
  private zoomScroll(g: NonNullable<Panel["gesture"]>, dx: number, dy: number, ease: boolean): void {
    if (ease) (g.sx += dx), (g.sy += dy);
    else (g.ix += dx), (g.iy += dy);
    this.zoomRun(g);
  }

  /** The gesture's frames, until its zoom is at its goal and its scroll all made. */
  private zoomRun(g: NonNullable<Panel["gesture"]>): void {
    const step = (t: number) => {
      g.frame = 0;
      const dt = t - g.last;
      g.f = zoomToward(g.f, g.goal, dt);
      g.last = t;
      // (most of the way in 150 ms, as a browser's smooth scroll; the last pixel at once)
      const k = 1 - Math.exp(-Math.max(0, dt) / 50);
      const tx = (Math.abs(g.sx) < 1 ? g.sx : g.sx * k) + g.ix;
      const ty = (Math.abs(g.sy) < 1 ? g.sy : g.sy * k) + g.iy;
      g.sx -= tx - g.ix;
      g.sy -= ty - g.iy;
      g.ix = g.iy = 0;
      this.zoomLay(g, false, tx, ty);
      if (g.f !== g.goal || g.sx || g.sy) g.frame = requestAnimationFrame(step);
    };
    if (!g.frame) g.frame = requestAnimationFrame((t) => ((g.last = t - 16), step(t)));
  }

  /**
   * The gesture's zoom now, as pdf.js's viewer zooms: the pages laid out at it each frame
   * (their old bitmaps stretched to their new boxes), the place under the pointer kept
   * there; one layout a frame, read by keepAt (snap reads no box of a page drawn at a
   * scale), the pages' text out of it. `final`: those drawn at another zoom asked for. Scaled by a transform about
   * the pointer while the gesture ran and laid out only when it rested, the pages were
   * not what the layout made of them (a narrow page is centred, the gaps between pages
   * keep their size, pages come into view as it zooms out): they jumped when it rested.
   */
  private zoomLay(g: NonNullable<Panel["gesture"]>, final = false, dx = 0, dy = 0): void {
    this.prefs.zoom = zoomOf(Number((g.from * g.f).toFixed(4)));
    this.zoomShown();
    const st = this.$("#stage");
    st.classList.remove("fit");
    // (the pages' text, for selection and find, out of the layout until the gesture rests:
    // SVG text, its glyphs laid out again at each size, was most of each frame's layout)
    st.classList.toggle("zooming", !final);
    // (the pages' text layers still to fill wait for the zoom to rest, Viewer.moved; at its
    // end, those shown before held out of the layout too, shown again a page a frame)
    if (final) this.viewer.holdText();
    else this.viewer.moved();
    this.viewer.redraw(true);
    // (scrolled by `dx`, `dy` too: the place kept moved by them, then the one under the pointer kept)
    if (g.at) this.viewer.keepAt(g.at, g.x - dx, g.y - dy);
    if (dx || dy) g.at = this.viewer.pointAt(g.x, g.y);
    if (final) this.viewer.redraw();
    // (a host's zoom label follows the gesture, frame by frame (Overleaf's % stayed at the old zoom))
    this.emit();
  }

  /** The zoom gesture rested: its last frame laid out, the zoom saved and told. */
  private zoomEnd(): void {
    const g = this.gesture;
    if (!g) return;
    // (still easing toward its goal: ended once there, not cut short by a jump)
    if (g.f !== g.goal || g.sx || g.sy || g.ix || g.iy) return void (g.end = setTimeout(() => this.zoomEnd(), 50));
    this.gesture = undefined;
    cancelAnimationFrame(g.frame);
    this.zoomLay(g, true);
    requestAnimationFrame(() => this.drawScrollMarks());
    this.save();
    this.emit();
  }

  /** The find field's matches, the one shown, and the search asked last. */
  private hits: { k: number; boxes: [number, number, number, number][] }[] = [];
  private hit = 0;
  private findSeq = 0;
  private findTimer: ReturnType<typeof setTimeout> | undefined;
  /** The pointer over the panel (in a host's page, its keys only then). */
  private hover = false;
  /** The pointer's last place over the pages (client pixels): where the zoom keys zoom. */
  private pointer: { x: number; y: number } | null = null;

  /** The find field opened (its text selected) or closed (the marks gone). */
  find(on: boolean): void {
    const box = this.$("#find");
    const q = this.$<HTMLInputElement>("#findq");
    box.hidden = !on;
    if (on) {
      q.focus();
      q.select();
      if (q.value) this.search(q.value);
      return;
    }
    this.findSeq++;
    this.hits = [];
    this.viewer.found([], 0);
    q.blur();
  }

  private search(q: string): void {
    const seq = ++this.findSeq;
    const n = this.$("#findn");
    if (!q.trim()) {
      this.hits = [];
      this.viewer.found([], 0);
      n.textContent = "";
      return;
    }
    void this.ev.onFind?.(q).then((hits) => {
      if (seq !== this.findSeq) return;
      this.hits = hits;
      // (the first match at or after the page in view)
      const at = hits.findIndex((h) => h.k >= this.viewer.page);
      this.hit = at < 0 ? 0 : at;
      this.showHit();
    });
  }

  private showHit(): void {
    const n = this.$("#findn");
    n.textContent = this.hits.length ? `${this.hit + 1} / ${this.hits.length}` : "0 / 0";
    n.classList.toggle("none", !this.hits.length);
    this.viewer.found(this.hits, this.hit);
  }

  /** Matches found by the host (a diff's change): marked, `cur` brought into view; [] clears. */
  reveal(hits: { k: number; boxes: [number, number, number, number][] }[], cur = 0): void {
    this.viewer.found(hits, cur);
  }

  /** The next match (`dir` 1) or the one before (−1), round the ends. */
  findNext(dir: 1 | -1): void {
    if (!this.hits.length) return;
    this.hit = (this.hit + dir + this.hits.length) % this.hits.length;
    this.showHit();
  }

  /** Find, and zoom by the wheel and its keys: in every host (`all`: the page's keys are the panel's). */
  private findAndZoom(all: boolean): void {
    const stage = this.$("#stage");
    this.win.addEventListener("pointerenter", () => (this.hover = true));
    stage.addEventListener("pointermove", (e) => (this.pointer = { x: e.clientX, y: e.clientY }), { passive: true });
    stage.addEventListener("pointerleave", () => (this.pointer = null));
    this.win.addEventListener("pointerleave", () => (this.hover = false));
    // (Ctrl+wheel, a trackpad's pinch too: the pages zoom at the pointer, not the browser's page)
    stage.addEventListener(
      "wheel",
      (e) => {
        const g = this.gesture;
        if (!e.ctrlKey && g) {
          // (a scroll while it zooms: the gesture's, see zoomScroll)
          e.preventDefault();
          const u = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? stage.clientHeight : 1;
          const x = e.shiftKey && !e.deltaX ? e.deltaY : e.deltaX, y = e.shiftKey && !e.deltaX ? 0 : e.deltaY;
          return this.zoomScroll(g, x * u, y * u, !matchMedia("(prefers-reduced-motion: reduce)").matches);
        }
        if (!e.ctrlKey) return;
        e.preventDefault();
        const r = stage.getBoundingClientRect();
        // (a mouse wheel's notch, lines or a whole step of pixels: one step
        // of 10%, as pdf.js's; a trackpad's pinch, small pixel deltas: in
        // proportion, as it goes)
        const notch = e.deltaMode !== 0 || Math.abs(e.deltaY) >= 50;
        const f = notch ? (e.deltaY < 0 ? 1.1 : 1 / 1.1) : Math.exp(-e.deltaY / 100);
        // (a notch eased to over a few frames, as a pinch goes: laid out at once it was a jump of 10% a notch)
        this.zoomAt(f, e.clientX - r.left, e.clientY - r.top, notch && !matchMedia("(prefers-reduced-motion: reduce)").matches);
      },
      { passive: false },
    );
    const q = this.$<HTMLInputElement>("#findq");
    q.addEventListener("input", () => {
      clearTimeout(this.findTimer);
      this.findTimer = setTimeout(() => this.search(q.value), 120);
    });
    q.addEventListener("keydown", (e) => {
      if (e.key === "Enter") this.findNext(e.shiftKey ? -1 : 1);
      else if (e.key === "Escape") this.find(false);
      else return;
      e.preventDefault();
      e.stopPropagation();
    });
    addEventListener(
      "keydown",
      (e) => {
        const ours = all || this.hover || this.root.activeElement != null;
        if (!ours || e.altKey || e.metaKey) return;
        // (the element the key went to, inside the panel's shadow root: a window's
        // listener sees `e.target` retargeted to the shadow host, so a "/" typed
        // in a note's text box opened the search)
        const into = (e.composedPath()[0] ?? e.target) as HTMLElement | null;
        const typing = !!into && into !== q && (into.isContentEditable || !!into.closest?.("input, textarea, select, [contenteditable=true], [contenteditable=\"\"]"));
        if (e.ctrlKey) {
          const k = e.key;
          if (k === "f" && this.ev.onFind) this.find(true);
          else if (k === "=" || k === "+") this.zoomStep(1);
          else if (k === "-") this.zoomStep(-1);
          else if (k === "0") this.zoomTo("fit");
          else return;
        } else if (typing || e.composedPath()[0] === q) return;
        else if (e.key === "/" && this.ev.onFind) this.find(true);
        else if ((e.key === "n" || e.key === "N") && !this.$("#find").hidden && this.hits.length) this.findNext(e.key === "n" ? 1 : -1);
        else if (e.key === "Escape" && !this.$("#find").hidden) this.find(false);
        else return;
        e.preventDefault();
        e.stopImmediatePropagation();
      },
      { capture: true },
    );
  }

  toggleDebug(): void {
    this.debugOn = !this.debugOn;
    this.ev.onDebug?.(this.debugOn);
    this.msg(this.debugOn ? tr("panel.debug_check_on") : tr("panel.debug_check_off"), false, true);
    this.emit();
  }

  /**
   * The timing popover under a host's own control (Overleaf's toolbar
   * status, where the panel's bar is hidden): moved out of the bar into the
   * window, at the control's left, just under it. Again: closed.
   */
  timingAt(anchor: Element, timings = false): void {
    // (its status naming errors: the problems, the timings under them; warnings alone: the timings it says)
    if (!timings && this.statusNamesErrors()) return this.diagnostics();
    const el = this.$("#m-time");
    if (!el.hidden) return this.menu(null);
    if (el.parentElement !== this.win) this.win.append(el);
    const a = anchor.getBoundingClientRect(), w = this.win.getBoundingClientRect();
    el.style.left = `${Math.max(6, Math.min(a.left - w.left, w.width - el.offsetWidth - 6, w.width - 346))}px`;
    el.style.top = `${Math.max(4, a.bottom - w.top + 4)}px`;
    this.menu("#m-time");
  }

  // ---- Settings: the panel's own rows and the host's, one dialog in every host ----

  /** The rows drawn (by data-id): what a click or a change sets. */
  private settingRows = new Map<string, SettingRow>();

  /**
   * The Settings dialog shown (drawn anew: the host's values as they are now)
   * or hidden. `at`: the section to show (a sub-heading's title, or a tab's
   * from before the sections, opens its section there); absent, the last one
   * shown, else the first.
   */
  async settings(on?: boolean, at?: string): Promise<void> {
    const el = this.$("#settings");
    // (toggled: open unless open, or closed by the press that toggles it, outside it)
    on ??= el.hidden && this.pressClosed !== el;
    if (!on) {
      this.tilesGone();
      if (!el.hidden) (el.hidden = true), this.emit();
      return;
    }
    // (a host's groups after the panel's own of the same title: a tab's title from before the sections, as its sub-heading now)
    const groups: SettingsGroup[] = this.ownSettings();
    for (const g of (await this.ev.settings?.()) ?? []) {
      const title = OLD_GROUPS[g.title] ?? g.title;
      const same = groups.find((x) => x.title === title);
      if (same) same.rows.push(...g.rows);
      else groups.push({ title, rows: [...g.rows], section: g.section });
    }
    for (const g of groups) {
      // (the margin beside the host's "Highlight follows", where there is one)
      const m = g.rows.findIndex((r) => r.id === "margin"), f = g.rows.findIndex((r) => r.id === "follow");
      if (m >= 0 && f >= 0) g.rows.splice(f + (f > m ? 0 : 1), 0, ...g.rows.splice(m, 1));
    }
    this.settingRows.clear();
    this.tilesGone();
    // (each section its sub-headings in order, a host's others after them; a section with no rows not offered)
    const sections = SECTIONS.map(([name, subs]) => {
      const mine = groups.filter((g) => g.rows.length && (g.section ?? settingsSection(g.title)) === name);
      return { name, groups: [...subs.map((t) => mine.find((g) => g.title === t)).filter((g): g is SettingsGroup => !!g), ...mine.filter((g) => !subs.includes(g.title))] };
    }).filter((x) => x.groups.length);
    if (at) this.settingsTab = settingsSection(at);
    // (none shown yet: the first, View; settingsSection would place "" in General)
    const k0 = this.settingsTab ? Math.max(0, sections.findIndex((x) => x.name === settingsSection(this.settingsTab))) : 0;
    el.replaceChildren(
      html`<header>${tr("panel.settings")}<label class="sfind">${icon("search", 16)}<input type="search" placeholder="${tr("panel.search")}" spellcheck="false" autocomplete="off" aria-label="${tr("panel.search_settings")}"></label><button type="button" class="ib" data-close aria-label="${tr("panel.close")}">${icon("close")}</button></header><nav class="stabs" role="tablist" aria-label="${tr("panel.sections")}">${sections.map((x, i) => html`<button type="button" role="tab" id="${`st-${x.name}`}" data-tab="${i}" data-section="${x.name}" aria-selected="${i === k0}">${groupLabel(x.name)}</button>`)}</nav><div class="sbody"></div><p class="snone" hidden>${tr("panel.no_setting_matches")}</p>`,
    );
    const body = el.querySelector<HTMLElement>(".sbody")!;
    for (const [i, x] of sections.entries()) {
      const sec = document.createElement("section");
      sec.setAttribute("role", "tabpanel");
      sec.setAttribute("aria-labelledby", `st-${x.name}`);
      sec.dataset.section = x.name;
      sec.hidden = i !== k0;
      for (const g of x.groups) {
        const box = html`<div class="sgroup" data-group="${g.title}"><h3 class="ssub"><span class="ssec">${`${groupLabel(x.name)} · `}</span>${groupLabel(g.title)}</h3></div>`.firstElementChild as HTMLElement;
        for (const r of g.rows) box.append(this.settingRow(r));
        sec.append(box);
      }
      body.append(sec);
    }
    const tabs = [...el.querySelectorAll<HTMLElement>("[data-tab]")];
    const q = el.querySelector<HTMLInputElement>(".sfind input")!;
    const show = (k: number) => {
      this.settingsTab = sections[k].name;
      tabs.forEach((b, i) => b.setAttribute("aria-selected", String(i === k)));
      body.querySelectorAll<HTMLElement>(":scope > section").forEach((s, i) => (s.hidden = i !== k));
      body.scrollTop = 0;
    };
    el.querySelector<HTMLElement>(".stabs")!.onclick = (e) => {
      const t = (e.target as HTMLElement).closest<HTMLElement>("[data-tab]");
      if (!t) return;
      if (q.value) (q.value = ""), this.settingsFind(el, "");
      show(Number(t.dataset.tab));
    };
    // (the search: every section's rows whose label, help or sub-heading has each word typed; cleared, the section shown before)
    const find = () => (this.settingsFind(el, q.value), !q.value && show(Math.max(0, sections.findIndex((x) => x.name === this.settingsTab))));
    q.oninput = find;
    q.onkeydown = (e) => {
      // (Esc: the search cleared first, then the dialog closed)
      if (e.key !== "Escape" || !q.value) return;
      (q.value = ""), find();
      e.preventDefault();
      e.stopPropagation();
    };
    el.hidden = false;
    // (a sub-heading asked for: scrolled to)
    const sub = at && at !== this.settingsTab ? body.querySelector<HTMLElement>(`.sgroup[data-group="${CSS.escape(OLD_GROUPS[at] ?? at)}"]`) : null;
    if (sub) body.scrollTop = sub.offsetTop;
    this.emit();
  }

  /** The Settings dialog's rows filtered by `text` (each word in a row's label, help or sub-heading), every section at once; empty, as it was. */
  private settingsFind(el: HTMLElement, text: string): void {
    const words = text.toLowerCase().split(/\s+/).filter(Boolean);
    el.classList.toggle("searching", words.length > 0);
    let any = false;
    for (const sec of el.querySelectorAll<HTMLElement>(".sbody > section")) {
      let inSec = false;
      for (const g of sec.querySelectorAll<HTMLElement>(".sgroup")) {
        let inGroup = false;
        const head = `${sec.dataset.section} ${g.dataset.group}`.toLowerCase();
        for (const row of g.querySelectorAll<HTMLElement>(":scope > .srow")) {
          const r = this.settingRows.get(row.dataset.id!);
          const said = [head, r?.label, r?.help, r?.disabled, ...Object.values(r?.under ?? {}).flatMap((u) => [u.label, u.help])].join(" ").toLowerCase();
          const hit = words.every((w) => said.includes(w));
          row.hidden = words.length > 0 && !hit;
          inGroup ||= hit;
        }
        g.hidden = words.length > 0 && !inGroup;
        inSec ||= inGroup;
      }
      if (words.length) sec.hidden = !inSec;
      any ||= inSec;
    }
    el.querySelector<HTMLElement>(".snone")!.hidden = !words.length || any;
    if (words.length) el.querySelectorAll<HTMLElement>("[data-tab]").forEach((b) => b.setAttribute("aria-selected", "false"));
  }

  /** The Settings section last shown. */
  private settingsTab = "";

  /** One row: its label and help, its control, a line for the host's error. */
  private settingRow(r: SettingRow): HTMLElement {
    this.settingRows.set(r.id, r);
    const row = document.createElement("div");
    row.className = `srow ${r.kind}${r.disabled ? " off" : ""}`;
    row.dataset.id = r.id;
    row.innerHTML = `<b class="lab"></b><div class="ctl"></div><small class="help"></small><div class="err" hidden></div>`;
    row.querySelector("b")!.textContent = r.label;
    row.querySelector("small")!.textContent = r.disabled ?? r.help ?? "";
    const ctl = row.querySelector(".ctl")!;
    const off = !!(r.disabled || !r.set);
    if (r.kind === "toggle") ctl.replaceChildren(html`<button type="button" role="switch" class="switch" aria-checked="${r.value === true}" aria-label="${r.label}" disabled="${off}"><i></i></button>`);
    else if (r.kind === "choice")
      ctl.replaceChildren(html`<div class="seg" role="group" aria-label="${r.label}">${(r.options ?? []).map(([v, l]) => html`<button type="button" data-v="${v}" aria-pressed="${r.value === v}" disabled="${off}">${l}</button>`)}</div>`);
    else if (r.kind === "select") {
      const s = document.createElement("select");
      s.setAttribute("aria-label", r.label);
      s.disabled = off;
      for (const [v, l] of r.options ?? []) s.append(new Option(l, v, v === r.value, v === r.value));
      ctl.append(s);
    } else if (r.kind === "picks") {
      const on = new Set(String(r.value ?? "").split(","));
      ctl.replaceChildren(html`<div class="seg" role="group" aria-label="${r.label}"><button type="button" data-all="1" disabled="${off}">${tr("panel.all")}</button><button type="button" data-all="0" disabled="${off}">${tr("panel.none")}</button></div>`);
      const grid = html`<div class="tiles" role="group" aria-label="${r.label}">${(r.options ?? []).map(([v, l]) => html`<button type="button" class="pick" role="checkbox" data-v="${v}" aria-checked="${String(on.has(v))}" disabled="${off}"><span class="lk"></span><span class="nm"><i class="box"></i>${l}</span></button>`)}</div>`;
      row.querySelector(".help")!.after(grid);
      if (r.tile) for (const b of row.querySelectorAll<HTMLElement>(".pick")) this.tileShown(b.querySelector(".lk")!, (box) => r.tile!(b.dataset.v!, box));
    } else if (r.kind === "swatches") {
      // (a tile's own rows (r.under) in its cell, under it: shown while it is picked)
      const grid = html`<div class="tiles" role="group" aria-label="${r.label}">${(r.options ?? []).map(([v, l]) => html`<span class="swc"><button type="button" class="sw" data-v="${v}" aria-pressed="${r.value === v}" disabled="${off}"><span class="art"><i></i><i></i><i></i><i></i></span>${l}</button></span>`)}</div>`;
      row.querySelector(".help")!.after(grid);
      for (const t of row.querySelectorAll<HTMLElement>(".sw")) {
        r.paint ? r.paint(t.dataset.v!, t.querySelector<HTMLElement>(".art")!) : this.waspSwatch(t, t.dataset.v as WaspColours);
        const u = r.under?.[t.dataset.v!];
        if (u) t.after(this.settingSub(u, r.value === t.dataset.v));
      }
    } else if (r.kind === "range") ctl.replaceChildren(html`<input type="range" min="0" max="${String(r.max ?? 100)}" step="5" value="${String(r.value ?? "")}" aria-label="${r.label}" disabled="${off}">`);
    else if (r.kind === "colors") {
      const [a, b] = String(r.value ?? "").split(",");
      ctl.replaceChildren(html`<span class="cols"><input type="color" value="${a ?? "#000000"}" aria-label="${tr("panel.colour_first", { label: r.label })}" disabled="${off}"><input type="color" value="${b ?? "#000000"}" aria-label="${tr("panel.colour_second", { label: r.label })}" disabled="${off}"></span>`);
    } else if (r.kind === "color")
      ctl.replaceChildren(
        html`<span class="cols">${r.reset ? html`<button type="button" class="rst" title="${r.reset.help}" aria-label="${`${r.label}: ${r.reset.help}`}" hidden="${String(r.value ?? "").toLowerCase() === r.reset.to}" disabled="${off}">${tr("panel.reset")}</button>` : ""}<input type="color" value="${String(r.value || "#000000")}" aria-label="${r.label}" disabled="${off}"></span>`,
      );
    else if (r.kind === "custom") {
      const made = r.make?.();
      if (made) row.querySelector(".help")!.after(made);
    } else if (r.kind === "action") ctl.replaceChildren(html`<button type="button" class="btn" disabled="${off}">${r.button ?? r.label}</button>`);
    else ctl.innerHTML = `<span class="val"></span>`, (ctl.querySelector(".val")!.textContent = String(r.value ?? ""));
    return row;
  }

  /** A swatches row's tiles' own rows shown with their tile picked, hidden with it not. */
  private subsShown(row: HTMLElement): void {
    for (const c of row.querySelectorAll<HTMLElement>(".swc")) {
      const sub = c.querySelector<HTMLElement>(":scope > .sub");
      if (sub) sub.hidden = c.querySelector(".sw")!.getAttribute("aria-pressed") !== "true";
    }
  }

  /** A tile's own row (SettingRow.under), compact under it: its pickers named by its label and help; `on` while its tile is picked. */
  private settingSub(r: SettingRow, on: boolean): HTMLElement {
    this.settingRows.set(r.id, r);
    // (each picker named by its option's label: Page, Text)
    const vals = String(r.value ?? "").split(",");
    const names = (r.options ?? []).map(([, l]) => l);
    const sub = html`<span class="srow ${r.kind} sub" data-id="${r.id}" title="${r.help ?? ""}" hidden="${!on}"><span class="cols">${vals.map((c, i) => html`<label><input type="color" value="${c || "#000000"}" aria-label="${`${r.label}: ${names[i] ?? i + 1}`}">${names[i] ?? ""}</label>`)}</span><span class="err" hidden></span></span>`;
    return sub.firstElementChild as HTMLElement;
  }

  /** A row's control used: its new value to the row's set, its error (if any) under it. */
  private async settingClicked(e: Event): Promise<void> {
    const t = e.target as HTMLElement;
    const row = t.closest<HTMLElement>(".srow");
    const r = row && this.settingRows.get(row.dataset.id!);
    if (!row || !r?.set || r.disabled) return;
    // (a colour's reset beside its picker: the picker back to the colour as it came, the button gone)
    if (r.reset && e.type === "click" && t.closest(".rst")) {
      const why = r.reset.set();
      const err = row.querySelector<HTMLElement>(".err")!;
      (err.hidden = !why), (err.textContent = why || "");
      if (why) return;
      r.value = r.reset.to;
      row.querySelector<HTMLInputElement>("input[type=color]")!.value = r.reset.to;
      row.querySelector<HTMLElement>(".rst")!.hidden = true;
      return;
    }
    let v: boolean | string | undefined;
    if (r.kind === "toggle" && e.type === "click" && t.closest(".switch")) v = r.value !== true;
    else if (r.kind === "choice" && e.type === "click") v = t.closest<HTMLElement>("[data-v]")?.dataset.v;
    else if (r.kind === "select" && e.type === "change") v = (t as HTMLSelectElement).value;
    else if (r.kind === "swatches" && e.type === "click") v = t.closest<HTMLElement>("[data-v]")?.dataset.v;
    else if (r.kind === "range" && e.type === "input") v = (t as HTMLInputElement).value;
    else if (r.kind === "colors" && e.type === "input") v = [...row.querySelectorAll<HTMLInputElement>("input")].map((i) => i.value).join(",");
    else if (r.kind === "color" && e.type === "input") v = (t as HTMLInputElement).value;
    else if (r.kind === "picks" && e.type === "click") {
      const all = t.closest<HTMLElement>("[data-all]")?.dataset.all, one = t.closest<HTMLElement>(".pick")?.dataset.v;
      const on = new Set(String(r.value ?? "").split(",").filter(Boolean));
      if (all) (r.options ?? []).forEach(([o]) => (all === "1" ? on.add(o) : on.delete(o)));
      else if (one) on.has(one) ? on.delete(one) : on.add(one);
      else return;
      v = (r.options ?? []).filter(([o]) => on.has(o)).map(([o]) => o).join(",");
    } else if (r.kind === "action" && e.type === "click" && t.closest(".btn")) v = undefined;
    else return;
    if (r.kind !== "action" && (v === undefined || v === r.value)) return;
    const err = row.querySelector<HTMLElement>(".err")!;
    const why = await r.set(v);
    err.hidden = !why;
    err.textContent = why || "";
    if (why) return;
    r.value = v;
    if (r.kind === "toggle") row.querySelector(".switch")!.setAttribute("aria-checked", String(v === true));
    if (r.kind === "choice" || r.kind === "swatches") row.querySelectorAll<HTMLElement>("[data-v]").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.v === v)));
    if (r.kind === "swatches") this.subsShown(row);
    if (r.reset) row.querySelector<HTMLElement>(".rst")!.hidden = String(v).toLowerCase() === r.reset.to;
    if (r.kind === "picks") {
      const on = new Set(String(v).split(","));
      row.querySelectorAll<HTMLElement>(".pick").forEach((b) => b.setAttribute("aria-checked", String(on.has(b.dataset.v!))));
    }
  }

  /** The picks tiles' pictures playing (each its stop), and what sees them on screen. */
  private tiles = new Map<Element, { play(): () => void; stop?: () => void }>();
  private tileSeen?: IntersectionObserver;

  /** `box`'s picture played while it is on screen (its tab shown, scrolled to), stopped when not (another tab, the dialog closed). */
  private tileShown(box: HTMLElement, play: (box: HTMLElement) => () => void): void {
    this.tileSeen ??= new IntersectionObserver((seen) => {
      for (const s of seen) {
        const t = this.tiles.get(s.target);
        if (!t) continue;
        if (s.isIntersecting && !t.stop) t.stop = t.play();
        else if (!s.isIntersecting && t.stop) t.stop(), (t.stop = undefined);
      }
    });
    this.tiles.set(box, { play: () => play(box) });
    this.tileSeen.observe(box);
  }

  /** Every tile's picture stopped, none watched (the dialog drawn anew, or closed). */
  private tilesGone(): void {
    this.tileSeen?.disconnect();
    for (const t of this.tiles.values()) t.stop?.();
    this.tiles.clear();
  }

  /** The panel's own rows: the main file, the pages' look, the debug check, the tips. */
  private ownSettings(): SettingsGroup[] {
    const ev = this.ev;
    // (a choice of the panel's: applied here, kept by the host)
    const pref = <K extends keyof ViewPrefs>(k: K, apply: (v: ViewPrefs[K]) => void) => async (v?: boolean | string) => {
      const why = await ev.onPref?.(k, v as ViewPrefs[K]);
      if (!why) apply(v as ViewPrefs[K]);
      return why;
    };
    const keep = ev.onPref ? undefined : tr("panel.not_available_here");
    const preview: SettingRow[] = [];
    const opening: SettingRow[] = [];
    const project: SettingRow[] = [];
    if (this.mainFiles.names.length)
      project.push({ id: "main", label: tr("panel.main_file"), help: tr("panel.file_phitex_builds"), kind: "select", options: this.mainFiles.names.map((n) => [n, n]), value: this.mainFiles.main ?? "", set: (v) => void ev.onMain(String(v)) });
    preview.push({
      id: "margin",
      label: tr("panel.scroll_margin"),
      help: tr("panel.how_far_highlight_that"),
      kind: "range",
      max: 45,
      value: String(this.prefs.margin),
      set: (v) => ((this.prefs.margin = Math.max(0, Math.min(45, Number(v) || 0))), this.marginApply(), this.save()),
    });
    const dark: SettingRow = { id: "dark-pdf", label: tr("panel.dark_pdf"), help: tr("panel.shows_pages_dark_colours"), kind: "choice", options: [["off", tr("panel.off")], ["on", tr("panel.on")], ["theme", tr("panel.match_theme")]], value: this.dark, disabled: keep, set: pref("dark-pdf", (d) => this.darkPdf(d)) };
    opening.push(
      {
        id: "opening",
        label: tr("panel.loading_animation"),
        help: tr("panel.plays_while_first_page"),
        kind: "picks",
        options: LOOKS.map((l): [string, string] => [l.id, l.name]),
        value: looksIn(this.look).join(","),
        disabled: keep,
        set: async (v) => {
          const l = lookFrom(String(v).split(","));
          const why = await ev.onPref?.("opening", l);
          if (!why) this.lookIs(l);
          return why;
        },
        tile: (id, box) => {
          box.classList.toggle("dark", this.sheetDark());
          return lookPreview(id, box, this.sheetDark(), (this.mainFiles.main ?? this.doc ?? "document.tex").split("/").pop()!, this.words.steps, hintsFor(this.kind)[0] ?? "");
        },
      },
    );
    const underline: SettingRow[] = [];
    if (ev.onBoxes) underline.push({ id: "underline", label: tr("panel.underline_problems_on_pages"), help: tr("panel.draws_wavy_line_under"), kind: "toggle", value: this.culpritsOn, disabled: keep, set: pref("underline", (on) => this.culpritsShown(on)) });
    // (the problems' filters, the same as the buttons at the top of the problems list)
    const problems: SettingRow[] = KINDS.map(([k, name]) => ({
      id: `kind-${k}`,
      label: name,
      help: KIND_HELP[k],
      kind: "toggle",
      value: !this.hiddenKinds.has(k),
      set: (on) => void (!!on === this.hiddenKinds.has(k) && this.toggleKind(k)),
    }));
    problems.push(...underline);
    const build: SettingRow[] = [];
    if (ev.onDebug) build.push({ id: "debug", label: tr("panel.debug_check"), help: tr("panel.compares_with_fresh_build"), kind: "toggle", value: this.debugOn, set: () => this.toggleDebug() });
    build.push({ id: "reload", label: tr("panel.reload_files"), help: tr("panel.read_project_s_files"), kind: "action", button: tr("panel.reload"), set: () => (this.settings(false), void ev.onReload()) });
    const tips: SettingRow[] = [{ id: "tips", label: tr("panel.feature_tips"), help: tr("panel.show_all_feature_tips"), kind: "action", button: tr("panel.show_again"), set: () => (this.tipsReset(), this.settings(false)) }];
    if (ev.onTour) tips.push({ id: "tour", label: tr("panel.tour"), kind: "action", button: tr("panel.take_tour"), set: () => (this.settings(false), ev.onTour!()) });
    if (ev.onNews) tips.push({ id: "news", label: tr("panel.what_s_new"), kind: "action", button: tr("panel.show"), set: () => (this.settings(false), ev.onNews!()) });
    const language: SettingRow[] = ev.language
      ? [
          {
            id: "language",
            label: tr("panel.language"),
            help: ev.language.help ?? tr("panel.language_help"),
            kind: "select",
            options: [[AUTO, tr("panel.language_auto")], ...LANGS.map((l): [string, string] => [l, LANG_NAMES[l]])],
            value: ev.language.value || AUTO,
            set: (v) => ev.language!.set(String(v)),
          },
        ]
      : [];
    // (by sub-heading: the sections and their order are SECTIONS')
    return [
      { title: "Language", rows: language },
      { title: "Preview", rows: preview },
      { title: "Links", rows: this.linkRows() },
      { title: "Loading", rows: opening },
      { title: "Page colours", rows: [dark, ...this.pageRows()] },
      { title: "Colour lines", rows: this.waspRows() },
      { title: "Project", rows: project },
      { title: "Builds", rows: build },
      { title: "Warnings and errors", rows: problems },
      ...((this.changes?.settingGroups() ?? []) as SettingsGroup[]),
      { title: "Updates and tips", rows: tips },
    ];
  }

  /** Start the pages at page `k`, `top` points down it (a tab opened at a place: its address said where). */
  startAt(k: number, top: number | null): void {
    this.viewer.startAt(k, top);
  }

  /** The links' switches and the reading aid (PanelPrefs) given to the viewer. */
  private linksShown(): void {
    const v = this.viewer, p = this.prefs;
    [v.peeks, v.backs, v.flashes, v.newTabs] = [p.peeks, p.backs, p.flashes, p.newTabs];
    if (!p.backs) v.backsOff();
    this.waspApply();
    this.pageApply();
  }

  // ---- Colour lines: the reading aid (wasp.ts), in Settings' Colours ----

  /** The aid as the prefs say (values a store kept checked: an older one's, a hand-edited one's). */
  private waspLook(): WaspLook {
    const p = this.prefs;
    const hex = (c: unknown, d: string) => (typeof c === "string" && /^#[0-9a-f]{6}$/i.test(c) ? c : d);
    const custom = Array.isArray(p.waspCustom) ? p.waspCustom : [];
    return {
      on: p.wasp === true,
      colours: p.waspColours === "custom" || WASP_PRESETS.some((x) => x.id === p.waspColours) ? p.waspColours : "classic",
      custom: [hex(custom[0], DEFAULTS.waspCustom[0]), hex(custom[1], DEFAULTS.waspCustom[1])],
      // (0 to 200, 100 the default: the first scale's 0 to 100 the same numbers)
      strength: Number.isFinite(p.waspStrength) ? Math.min(200, Math.max(0, p.waspStrength)) / 100 : 1,
      length: Number.isFinite(p.waspLength) ? Math.min(200, Math.max(0, p.waspLength)) / 100 : 1,
      text: p.waspText === "all" ? "all" : "body",
    };
  }

  /** The sample in the tab (null: the tab not drawn). */
  private waspSample: HTMLElement | null = null;

  /**
   * The aid as chosen: the viewer told (on, which text), the colours put
   * in the panel's variables (print.ts's bands read them: nothing drawn
   * again for a colour or the strength), the tab's sample and Custom's
   * swatch shown with them.
   */
  private waspApply(): void {
    const l = this.waspLook();
    const c = waspColours(l);
    const st = this.win.style;
    st.setProperty("--ph-wasp0", c.light[0]);
    st.setProperty("--ph-wasp1", c.light[1]);
    st.setProperty("--ph-wasp0-dark", c.dark[0]);
    st.setProperty("--ph-wasp1-dark", c.dark[1]);
    this.viewer.waspShown(l.on, l.text === "all", l.length);
    const box = this.waspSample;
    if (box?.isConnected) {
      const dark = this.sheetDark();
      box.classList.toggle("dark", dark);
      const [a, b] = dark ? c.dark : c.light, ink = dark ? "#ffffff" : "#000000";
      // (the heading a line of its own only for All text, as on the pages)
      const all = l.text === "all";
      box.querySelectorAll("i").forEach((band, k) => {
        const n = all ? k : k - 1, col = Math.floor(n / 2) % 2 ? b : a;
        const [i, k2] = stopsAt(n % 2 ? 1 : 0, l.length).map((x) => `${(x * 100).toFixed(1)}%`);
        // (drawn on or off: the sample is how the colours chosen look, to see before turning them on)
        band.style.background = n >= 0 ? `linear-gradient(to right, ${n % 2 ? `${col} ${k2}, ${ink} ${i}` : `${ink} ${i}, ${col} ${k2}`})` : "none";
      });
    }
    this.$("#settings").querySelectorAll<HTMLElement>('.srow[data-id="wasp-colours"] .sw').forEach((t) => this.waspSwatch(t, t.dataset.v as WaspColours));
  }

  /** A swatches tile's art: two lines of each colour's fade, as on the pages (Dark PDF's, the pages dark). */
  private waspSwatch(tile: HTMLElement, id: WaspColours): void {
    const art = tile.querySelector<HTMLElement>(".art");
    if (!art) return;
    const dark = this.sheetDark();
    const c = waspColours({ ...this.waspLook(), colours: id, strength: 1 });
    const [a, b] = dark ? c.dark : c.light, ink = dark ? "#e1e1e1" : "#202020";
    art.classList.toggle("dark", dark);
    const fades = [`${ink}, ${a}`, `${a}, ${ink}`, `${ink}, ${b}`, `${b}, ${ink}`];
    art.querySelectorAll("i").forEach((line, n) => (line.style.background = `linear-gradient(to right, ${fades[n]})`));
  }

  // ---- Page colours: the pages recoloured by a filter over what is drawn (a GPU pass: nothing redrawn, no keystroke's cost) ----

  /** The colours as the prefs say (values a store kept checked). */
  private pageLook(): { id: PageColours; page: string; text: string; mark: string } {
    const p = this.prefs;
    const hex = (c: unknown, d: string) => (typeof c === "string" && /^#[0-9a-f]{6}$/i.test(c) ? c.toLowerCase() : d);
    const id: PageColours = p.pageColours in PAGE_COLOURS || p.pageColours === "custom" ? p.pageColours : "paper";
    const custom = Array.isArray(p.pageCustom) ? p.pageCustom : [];
    const [page, text] = id === "custom" ? [hex(custom[0], DEFAULTS.pageCustom[0]), hex(custom[1], DEFAULTS.pageCustom[1])] : id === "paper" ? ["#ffffff", "#000000"] : PAGE_COLOURS[id as Exclude<PageColours, "custom" | "paper">];
    return { id, page, text, mark: hex(p.markColour, "") };
  }

  /**
   * The pages' colours put on: white to the page's colour and black to the
   * text's, every shade between them by its lightness (an SVG colour
   * matrix the canvases' CSS filter names: the GPU's, per frame, nothing
   * drawn again); off for Paper, and under Dark PDF, whose own filter
   * wins. A page darker than its text is a dark sheet: Colour lines'
   * blend and an opening's art follow it. The marker's colour in the
   * panel's variables.
   */
  /** What pageApply last put on (it runs at each of a host's layout passes: nothing written again for the same). */
  private pageKey = "";

  private pageApply(): void {
    const l = this.pageLook();
    const on = l.id !== "paper" && !this.sheetDarkPdf();
    const key = `${on}|${l.page}|${l.text}|${l.mark}`;
    if (key === this.pageKey) return;
    this.pageKey = key;
    const rgb = (h: string) => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16) / 255);
    const [bg, fg] = [rgb(l.page), rgb(l.text)];
    const lum = (c: number[]) => 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    if (on) {
      let svg = this.win.querySelector<SVGSVGElement>(":scope > svg.phx-theme");
      if (!svg) {
        svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
        svg.setAttribute("class", "phx-theme");
        svg.setAttribute("aria-hidden", "true");
        svg.innerHTML = `<filter id="phx-page-colours" color-interpolation-filters="sRGB"><feColorMatrix type="matrix"/></filter>`;
        this.win.prepend(svg);
      }
      // (out = text + (page − text) × lightness, each channel; alpha kept)
      const row = (c: number) => { const d = bg[c] - fg[c]; return `${(d * 0.2126).toFixed(5)} ${(d * 0.7152).toFixed(5)} ${(d * 0.0722).toFixed(5)} 0 ${fg[c].toFixed(5)}`; };
      svg.querySelector("feColorMatrix")!.setAttribute("values", `${row(0)} ${row(1)} ${row(2)} 0 0 0 1 0`);
    }
    this.win.classList.toggle("paged", on);
    this.win.classList.toggle("paged-dark", on && lum(bg) < lum(fg));
    const st = this.win.style;
    // (the sheet's colour, for what is drawn over it in the page's own colour: Blame's veil)
    if (on) st.setProperty("--ph-sheet", l.page);
    else st.removeProperty("--ph-sheet");
    if (l.mark) (st.setProperty("--ph-mark-fill", `color-mix(in srgb, ${l.mark} 45%, transparent)`), st.setProperty("--ph-mark-line", `color-mix(in srgb, ${l.mark} 85%, transparent)`));
    else (st.removeProperty("--ph-mark-fill"), st.removeProperty("--ph-mark-line"));
    this.$("#settings")?.querySelectorAll<HTMLElement>('.srow[data-id="page-colours"] .sw').forEach((t) => this.pageSwatch(t.dataset.v!, t.querySelector<HTMLElement>(".art")!));
  }

  /** Dark PDF's filter on (the user's switch, or Overleaf's own dark PDF when docked). */
  private sheetDarkPdf(): boolean {
    return this.win.classList.contains("dark-pdf") || (this.win.classList.contains("docked") && this.win.classList.contains("pdf-dark"));
  }

  /** A preset's tile: a page's corner in its colours, three lines of its text. */
  private pageSwatch(id: string, art: HTMLElement): void {
    const l = this.pageLook();
    const [page, text] = id === "custom" ? [l.id === "custom" ? l.page : DEFAULTS.pageCustom[0], l.id === "custom" ? l.text : DEFAULTS.pageCustom[1]] : id === "paper" ? ["#ffffff", "#000000"] : PAGE_COLOURS[id as Exclude<PageColours, "custom" | "paper">];
    art.style.background = page;
    art.style.boxShadow = "inset 0 0 0 1px rgb(127 127 127 / 35%)";
    art.querySelectorAll("i").forEach((line, n) => (line.style.background = n === 3 ? "transparent" : text));
  }

  /** Settings' Page colours: a preset or Custom's two, and the marker's colour. */
  private pageRows(): SettingRow[] {
    const l = this.pageLook();
    const kept = (f: () => void) => {
      f();
      this.pageApply();
      this.save();
    };
    const opts: [string, string][] = [["paper", tr("panel.paper")], ["sepia", tr("panel.sepia")], ["dark", tr("panel.dark")], ["contrast", tr("panel.high_contrast")], ["custom", tr("panel.custom")]];
    return [
      {
        id: "page-colours",
        label: tr("panel.page_colours"),
        help: tr("panel.changes_colours_page_background"),
        kind: "swatches",
        options: opts,
        value: l.id,
        paint: (v, art) => this.pageSwatch(v, art),
        set: (v) => kept(() => (this.prefs.pageColours = (String(v) as PageColours))),
        // (Custom's two pickers under its tile, while it is picked)
        under: {
          custom: {
            id: "page-custom",
            label: tr("panel.custom_page_text_colours"),
            help: tr("panel.page_colour_text_colour"),
            kind: "colors",
            options: [["page", tr("panel.page")], ["text", tr("panel.text")]],
            value: (l.id === "custom" ? [l.page, l.text] : DEFAULTS.pageCustom).join(","),
            set: (v) =>
              kept(() => {
                const [a, b] = String(v).split(",");
                this.prefs.pageCustom = [a, b];
                this.prefs.pageColours = "custom";
                this.customPicked("page-colours");
              }),
          },
        },
      },
      {
        id: "mark-colour",
        label: tr("panel.marker"),
        help: tr("panel.highlight_that_shows_your"),
        kind: "color",
        value: l.mark || MARK,
        set: (v) => kept(() => (this.prefs.markColour = String(v))),
        reset: { to: MARK, help: tr("panel.reset_default_amber"), set: () => kept(() => (this.prefs.markColour = "")) },
      },
    ];
  }

  /** A swatches row's Custom picked by its pickers (Custom chosen with them): its tile pressed. */
  private customPicked(id: string): void {
    const r = this.settingRows.get(id);
    if (r) r.value = "custom";
    const row = this.$("#settings").querySelector<HTMLElement>(`.srow[data-id="${id}"]`);
    row?.querySelectorAll<HTMLElement>(".sw").forEach((t) => t.setAttribute("aria-pressed", String(t.dataset.v === "custom")));
    if (row) this.subsShown(row);
  }

  /** Settings' Colour lines: on or off, the colours, the strength, which text, and a sample of them. */
  private waspRows(): SettingRow[] {
    const p = this.prefs, l = this.waspLook();
    const kept = <K extends keyof PanelPrefs>(k: K, v: PanelPrefs[K]) => {
      p[k] = v;
      this.waspApply();
      this.save();
    };
    const colours: [string, string][] = [...WASP_PRESETS.map((x): [string, string] => [x.id, x.name]), ["custom", tr("panel.custom")]];
    const sample = () => {
      // (a paragraph's lines, as a page sets them: the text's ink, a band over each)
      const box = html`<div class="wsample" aria-hidden="true"><span class="h">${tr("panel.1_introduction")}<i></i></span><span>${tr("panel.each_line_text_fades")}<i></i></span><span>${tr("panel.next_line_starts_with")}<i></i></span><span>${tr("panel.helps_your_eyes_find")}<i></i></span><span>${tr("panel.you_read_colour_changes")}<i></i></span></div>`.firstElementChild as HTMLElement;
      this.waspSample = box;
      // (its bands drawn in waspApply)
      queueMicrotask(() => this.waspApply());
      return box;
    };
    return [
      { id: "wasp", label: tr("panel.colour_lines"), help: tr("panel.reading_aid_each_line"), kind: "toggle", value: l.on, set: (on) => kept("wasp", on === true) },
      {
        id: "wasp-colours",
        label: tr("panel.colours"),
        help: tr("panel.lines_alternate_between_two"),
        kind: "swatches",
        options: colours,
        value: l.colours,
        set: (v) => kept("waspColours", String(v) as WaspColours),
        // (Custom's two pickers under its tile, while it is picked)
        under: { custom: { id: "wasp-custom", label: tr("panel.custom_colours"), help: tr("panel.your_two_colours_with"), kind: "colors", options: [["1", tr("panel.first")], ["2", tr("panel.second")]], value: l.custom.join(","), set: (v) => this.waspCustomSet(String(v)) } },
      },
      { id: "wasp-strength", label: tr("panel.strength"), help: tr("panel.how_strong_colour_from"), kind: "range", max: 200, value: String(Math.round(l.strength * 100)), set: (v) => kept("waspStrength", Number(v)) },
      { id: "wasp-length", label: tr("panel.fade_length"), help: tr("panel.how_far_along_each"), kind: "range", max: 200, value: String(Math.round(l.length * 100)), set: (v) => kept("waspLength", Number(v)) },
      { id: "wasp-text", label: tr("panel.which_text"), help: tr("panel.all_text_includes_headings"), kind: "choice", options: [["body", tr("panel.body_text_only")], ["all", tr("panel.all_text")]], value: l.text, set: (v) => kept("waspText", v === "all" ? "all" : "body") },
      { id: "wasp-sample", label: tr("panel.sample"), kind: "custom", make: sample },
    ];
  }

  /** Custom's colours picked: kept, and Custom chosen (its swatch ticked). */
  private waspCustomSet(v: string): void {
    const [a, b] = v.split(",");
    this.prefs.waspCustom = [a, b];
    this.prefs.waspColours = "custom";
    this.customPicked("wasp-colours");
    this.waspApply();
    this.save();
  }

  /** Settings' Links: each feature of the links on or off, kept with the panel's own choices (every host's). */
  private linkRows(): SettingRow[] {
    const sw = (k: "peeks" | "backs" | "flashes" | "newTabs") => (on?: boolean | string) => {
      this.prefs[k] = on === true;
      this.linksShown();
      this.save();
    };
    const rows: SettingRow[] = [
      { id: "peeks", label: tr("panel.preview_links_on_hover"), help: tr("panel.hover_over_link_see"), kind: "toggle", value: this.prefs.peeks, set: sw("peeks") },
      { id: "backs", label: tr("panel.back_forward_after_jump"), help: tr("panel.after_you_follow_link"), kind: "toggle", value: this.prefs.backs, set: sw("backs") },
      { id: "flashes", label: tr("panel.highlight_link_targets"), help: tr("panel.briefly_highlights_place_link"), kind: "toggle", value: this.prefs.flashes, set: sw("flashes") },
    ];
    if (this.ev.onOpenAt) rows.push({ id: "newTabs", label: tr("panel.ctrl_click_opens_new"), help: tr("panel.ctrl_click_click_on"), kind: "toggle", value: this.prefs.newTabs, set: sw("newTabs") });
    return rows;
  }

  /** The highlight's scroll margin as chosen, given to the viewer. */
  private marginApply(): void {
    const m = Number(this.prefs.margin);
    this.viewer.margin = Number.isFinite(m) ? Math.max(0, Math.min(45, m)) / 100 : DEFAULTS.margin / 100;
  }

  /** The panel's own choices as the host keeps them (ViewPrefs): applied, not told back. */
  viewPrefs(p: Partial<ViewPrefs>): void {
    if (p["dark-pdf"]) this.darkPdf(p["dark-pdf"]);
    if (p.opening) this.lookIs(lookOf(p.opening));
    if (p.underline !== undefined && p.underline !== this.culpritsOn) this.culpritsShown(p.underline);
  }

  /** Repaints so far: the first is the first build's. */
  private paints = 0;

  /** Where the pages' strips say the last frame's numbers (drawn, kept, watch, probe, draw, fetch, compose): under the ⚡ chip's. */
  stripsChip(): HTMLElement {
    return this.$("#stripsline");
  }

  /** A repaint reached the screen, `ms` after its keystroke: the status says how fast. */
  painted(ms: number): void {
    // (the first paint is the first build's: downloads, the format, the whole document; the status says so, not "Built · 14906 ms")
    const first = this.paints++ === 0;
    // (the first: the time the writer waited, opening to page (the walk), not the engine's last part)
    if (first) this.walkEnd();
    if (first && this.walk?.ms !== undefined) ms = this.walk.ms;
    this.speed = { ms, at: performance.now(), first };
    // (each repaint's time is the status's, "Built · 14 ms", and its popover's
    // with the build's parts and the strips' numbers: nothing over the pages, the user's)
    this.$("#speedms").textContent = this.speed.first ? tr("panel.speed_first_page", { ms: dur(ms) }) : `⚡ ${dur(ms)}`;
    this.renderStatus();
    if (!this.$("#m-time").hidden) this.timing();
    this.emit();
  }

  // ---- Dark PDF: the user's choice, Off by default (a static filter: it inverts figures too) ----

  private dark: DarkPdf = "off";
  private darkQuery = matchMedia("(prefers-color-scheme: dark)");

  /** Dark pages off, on, or as the host's theme is (the host keeps the choice: viewPrefs). */
  darkPdf(d: DarkPdf): void {
    this.dark = d;
    this.darkQuery.onchange = () => this.applyDark();
    this.applyDark();
  }

  /** The loading animation (the host keeps the choice: viewPrefs). */
  private look: OpeningLook = "random";
  /** The looks chosen: what they read ahead read now. */
  private lookIs(l: OpeningLook): void {
    this.look = l;
    lookReady(l);
  }
  /** The last one played (random plays another). */
  private lastLook: string | null = null;

  /** The host page's own theme (theme()): undefined, never said. */
  private pageTheme: "dark" | "light" | null | undefined = undefined;

  /**
   * The host page's theme: "dark" or "light" as its own toggle says, null
   * to follow the system (prefers-color-scheme). For hosts whose page has a
   * toggle of its own (the web frontend); Overleaf's comes from dock(), VS
   * Code's from its body.
   */
  theme(t: "dark" | "light" | null): void {
    this.pageTheme = t;
    this.win.classList.toggle("dark", t === "dark");
    this.win.classList.toggle("light", t === "light");
    this.applyDark();
  }

  /** Whether the host's theme is dark: Overleaf's (dock() says), VS Code's (its body's class), the page's (theme()), the system's. */
  private hostDark(): boolean {
    if (this.kind === "overleaf") return !this.win.classList.contains("light");
    if (this.kind === "vscode") return !/\bvscode-light\b/.test(document.body.className);
    return this.pageTheme ? this.pageTheme === "dark" : this.darkQuery.matches;
  }

  private applyDark(): void {
    this.win.classList.toggle("dark-pdf", this.dark === "on" || (this.dark === "theme" && this.hostDark()));
    this.pageApply();
    // (Colour lines' sample and swatches, open in Settings: as the pages are now)
    if (this.waspSample?.isConnected) this.waspApply();
  }

  // ---- Feature tips, each once (own-bar hosts; Overleaf's toolbar has the extension's) ----

  private tipAt = -1;
  private tipList: typeof TIPS = [];
  /** The listener closing the tip shown when its control is used. */
  private tipUsed?: AbortController;

  /**
   * The tips now: those not seen yet, where the host keeps them from showing
   * by themselves (PanelOptions.tips false: after its own); `all`, the tour
   * itself, every tip from the first (a host's own "Take the tour").
   */
  tour(all = false): void {
    this.tips(all ? "all" : "unseen", true);
  }

  /**
   * The tips, from the first: those not seen yet (a first visit), the new
   * features' (What's new: `fresh`), or every one (the tour); `asked`: the
   * host's tour().
   */
  /** A tip's id seen, or one merged into it since ("timing", the status's own tip, is "live" now: one tip per control). */
  private seenTip(id: string): boolean {
    return this.seenIds.has(id) || (id === "live" && this.seenIds.has("timing"));
  }

  /** The tips seen: this browser's, and the host's (tipsSeen). */
  private seenIds = (() => {
    try {
      return new Set<string>(JSON.parse(localStorage.getItem("phitex.tips.seen") ?? "[]"));
    } catch {
      return new Set<string>();
    }
  })();

  /** The tips seen as the host keeps them (the watch: the user's phitex.toml, the same on every port): not offered by themselves again. */
  tipsSeen(ids: string[]): void {
    for (const id of ids) this.seenIds.add(id);
    // (one offered meanwhile and seen now: gone)
    if (!this.$("#tip").hidden && this.tipList.every((t) => this.seenTip(t.id))) this.tip(-1);
  }

  /** Every tip unseen again (Settings' Show again): offered from the start at the next page. */
  tipsReset(): void {
    this.seenIds.clear();
    try {
      localStorage.removeItem("phitex.tips.seen");
    } catch {
      /* (none kept) */
    }
    this.tips("unseen", true);
  }

  /** The tips `which` offers here: every one, the new ones, or the ones not seen; none where no tip is offered (another host's bar, the panel folded, the unseen ones not by themselves). */
  private offered(which: "unseen" | "fresh" | "all", asked = false): typeof TIPS {
    if (!this.ownBar || this.prefs.collapsed || (which === "unseen" && !asked && !this.autoTips)) return [];
    // (Overleaf's welcome callout says "as you type" already: not twice)
    const offered = TIPS.filter((t) => !(t.id === "changes" && (!this.changes || this.ownChanges)) && !(t.id === "contents" && !this.contents) && !(t.id === "live" && this.kind === "overleaf"));
    return which === "all" ? offered : which === "fresh" ? offered.filter((t) => t.fresh) : offered.filter((t) => !this.seenTip(t.id));
  }

  private tips(which: "unseen" | "fresh" | "all", asked = false): void {
    if (!this.ownBar || this.prefs.collapsed || (which === "unseen" && !asked && !this.autoTips)) return;
    // (one tour a visit, by itself: none again till the next, and the next none of these, it is
    // the same tour: a first visit's "1 of 6" left half-way came back as "1 of 4" the visit after)
    if (which === "unseen" && !asked && this.toured) return;
    this.freshUser ??= !TIPS.some((t) => this.seenIds.has(t.id));
    this.tipList = this.offered(which, asked);
    if (which === "unseen" && this.tipList.length) (this.toured = true), this.seen(this.tipList.map((t) => t.id));
    this.tip(0);
  }
  /** The tour shown by itself this visit. */
  private toured = false;
  /** No tip ever seen before this visit: every feature is new to them, none said "New". */
  private freshUser: boolean | null = null;

  /** Tips seen: not offered by themselves again (What's new and the tour still show them). */
  private seen(ids: string[]): void {
    const before = this.seenIds.size;
    for (const id of ids) this.seenIds.add(id);
    if (this.seenIds.size === before) return;
    try {
      localStorage.setItem("phitex.tips.seen", JSON.stringify([...this.seenIds]));
    } catch {
      /* (the host's copy only) */
    }
    this.ev.onTipsSeen?.([...this.seenIds]);
  }

  /** The control tip `t` points at (one hidden at this width: the menu that holds it). */
  private tipTarget(t: (typeof TIPS)[number]): HTMLElement {
    const target = this.$(t.at);
    return !target || !target.offsetParent ? this.$("#b-more") : target;
  }

  /** Tip `i` of `list` drawn in its card and placed under its control (shown: `hidden` off; nothing else of the tour). */
  private tipCard(list: typeof TIPS, i: number): HTMLElement {
    const el = this.$("#tip");
    const t = list[i];
    el.replaceChildren(html`<h4>${t.fresh && !this.freshUser ? html`<span class="new">${tr("panel.new")}</span>` : ""}${t.title}</h4>${t.demo()}<p>${t.text}</p><div class="acts"><span class="n">${tr("panel.step_of", { i: i + 1, n: list.length })}</span><button type="button" data-t="skip">${tr("panel.skip")}</button><button type="button" class="primary" data-t="next">${i + 1 < list.length ? tr("panel.next") : tr("panel.got_it")}</button></div>`);
    el.hidden = false;
    // (floating, as a popover does: the pages never move for a tip (they were pushed down by the
    // tallest tip's height until "Got it"). Under its control, its arrow at it; beside the pages,
    // in the stage's margin, where the margin has room for it, so it covers none of a page)
    const bar = this.$(".bar").getBoundingClientRect(), r = this.tipTarget(t).getBoundingClientRect(), w = el.offsetWidth;
    const cx = r.left + r.width / 2 - bar.left;
    let left = Math.max(8, Math.min(bar.width - w - 8, cx - w / 2));
    const st = this.$("#stage").getBoundingClientRect(), slots = [...this.$("#viewer").querySelectorAll<HTMLElement>(".slot")].map((e) => e.getBoundingClientRect()).filter((p) => p.bottom > st.top && p.top < st.bottom && p.width > 0);
    el.classList.remove("compact", "open");
    if (slots.length) {
      const pl = Math.min(...slots.map((p) => p.left)) - bar.left, pr = Math.max(...slots.map((p) => p.right)) - bar.left, sl = st.left - bar.left, sr = st.right - bar.left - 14;
      const over = left < pr && left + w > pl;
      if (over && sr - pr >= w + 16 && (cx >= (pl + pr) / 2 || pl - sl < w + 16)) left = Math.min(sr - w - 8, Math.max(pr + 8, cx - w / 2));
      else if (over && pl - sl >= w + 16) left = Math.max(sl + 8, Math.min(pl - w - 8, cx - w / 2));
      // (no margin for it: one line under its control, over the page's top margin, never over what is on
      // the page (a mark, a link); the whole card when its title is clicked)
      else if (over) {
        el.classList.add("compact");
        const cw = el.offsetWidth;
        left = Math.max(8, Math.min(bar.width - cw - 8, cx - cw / 2));
        Object.assign(el.style, { left: `${left}px`, top: `${r.bottom - bar.top + 9}px` });
        el.style.setProperty("--ax", `${Math.max(14, Math.min(cw - 14, cx - left))}px`);
        return el;
      }
    }
    Object.assign(el.style, { left: `${left}px`, top: `${r.bottom - bar.top + 9}px` });
    el.style.setProperty("--ax", `${Math.max(14, Math.min(w - 14, cx - left))}px`);
    return el;
  }

  private tip(i: number): void {
    const el = this.$("#tip");
    this.root.querySelectorAll(".ringed").forEach((e) => e.classList.remove("ringed"));
    this.tipUsed?.abort();
    this.tipUsed = undefined;
    this.tipAt = i;
    const t = this.tipList[i];
    if (!t) return void (el.hidden = true);
    this.seen([t.id]);
    const target = this.tipTarget(t);
    // (its control open already (a click before the tip came): used, so seen; the next one, under none of it)
    if (target.getAttribute("aria-expanded") === "true") return this.tip(i + 1);
    target.classList.add("ringed");
    // (the control it points at used: the tip has done its work and goes, the tour
    // with it; left open, it covered what the control opened, Compare's Next)
    const used = (this.tipUsed = new AbortController());
    target.addEventListener("click", () => this.tip(-1), { capture: true, once: true, signal: used.signal });
    this.tipCard(this.tipList, i);
    el.onclick = (e) => {
      e.stopPropagation();
      // (a one-line tip: its title opens the whole card)
      if (el.classList.contains("compact") && (e.target as HTMLElement).closest("h4")) return void el.classList.toggle("open");
      const a = (e.target as HTMLElement).closest<HTMLElement>("[data-t]")?.dataset.t;
      // (Skip ends the tour: every card of it seen, so none comes back unasked)
      if (a === "skip") this.seen(this.tipList.map((t) => t.id));
      if (a) this.tip(a === "next" ? i + 1 : -1);
    };
  }

    /**
   * The diff's bar over the page (null: none): against which version, the
   * changes and the one at, and its controls. `showing` "diff" or "current":
   * which of the two the page is (toggled with "d").
   */
  diffBar(d: DiffBar | null, on?: DiffBarActions): void {
    const el = this.$("#diffbar");
    if (!d) {
      el.className = "diffbar";
      el.innerHTML = "";
      return;
    }
    const n = d.busy ? html`<span class="n busy">${d.busy}</span>` : html`<span class="n">${d.changes ? (d.at > 0 ? tr("panel.change_at_of", { at: d.at, n: d.changes }) : tr("panel.n_changes", { n: d.changes })) : tr("panel.no_changes")}</span>`;
    const stuck = !!d.busy || !d.changes;
    // (which pages are shown, said by a switch of two, the one shown pressed;
    // the diff's style a click away on its own half: D switches)
    el.replaceChildren(html`<span class="what" title="${tr("panel.title_against_current", { title: d.title })}">${tr("panel.title_vs_current", { title: d.title })} <small>${d.when}</small></span><button data-a="prev" title="${tr("panel.previous_change_shift_n")}" disabled="${stuck}">‹</button>${n}<button data-a="next" title="${tr("panel.next_change_n")}" disabled="${stuck}">›</button><span class="sep"></span><span class="seg" role="group" aria-label="${tr("panel.pages_shown_d")}"><button data-a="${d.showing === "diff" ? "settings" : "toggle"}" class="on-diff" aria-pressed="${d.showing === "diff"}" title="${d.showing === "diff" ? tr("panel.showing_diff_click_for") : tr("panel.show_diff_d")}">${tr("panel.diff")}${d.showing === "diff" ? html` <span class="chev" aria-label="${tr("panel.diff_style")}">▾</span>` : ""}</button><button data-a="${d.showing === "current" ? "" : "toggle"}" class="on-current" aria-pressed="${d.showing === "current"}" title="${d.showing === "current" ? tr("panel.showing_current_version") : tr("panel.show_current_version_d")}">${tr("panel.current")}</button></span><button data-a="pdf" title="${tr("panel.download_diff_pdf")}" disabled="${!!d.busy}">${tr("panel.pdf")}</button><button data-a="tex" title="${tr("panel.download_diff_tex")}" disabled="${!!d.busy}">${tr("panel.tex")}</button><button data-a="settings" title="${tr("panel.diff_style_colours_markup")}" aria-label="${tr("panel.diff_style")}">⚙</button><button data-a="close" title="${tr("panel.stop_comparing")}" aria-label="${tr("panel.stop_comparing")}">✕</button>`);
    el.className = "diffbar on";
    el.onclick = (e) => {
      const a = (e.target as HTMLElement).closest<HTMLElement>("button[data-a]")?.dataset.a as keyof DiffBarActions | undefined;
      if (a) on?.[a]?.();
    };
  }

  /**
   * The diff's style, a popover under the bar (null: shut): latexdiff's
   * markup and subtype, and the two colors, `change` called on each pick.
   */
  diffSettings(look: DiffLook | null, change?: (l: DiffLook) => void, defaults?: DiffLook): void {
    const el = this.$("#diffset");
    if (!look) {
      el.className = "menu diffset";
      return;
    }
    // (the look comes from a host, a store or a server: its colors go into
    // attributes, so only #rrggbb is taken, its names only as the lists have them)
    look = { ...look, add_color: safeColor(look.add_color, "#1347ae"), del_color: safeColor(look.del_color, "#bb1b1b") };
    // (the styles, and change bars in the margin as a switch beside them:
    // latexdiff's types with bars are a style's with them, where it has one)
    const MARKUP: [string, string][] = [
      ["underline", tr("panel.underline")], ["ctraditional", tr("panel.color_font")], ["traditional", tr("panel.font")], ["cfont", tr("panel.color_size")],
      ["fontstrike", tr("panel.strike")], ["bold", tr("panel.bold")], ["invisible", tr("panel.hide_deletions")],
    ];
    const WITH_BARS: Record<string, string> = { underline: "culinechbar", cfont: "cfontchbar", invisible: "changebar", ctraditional: "cchangebar" };
    const BASE: Record<string, string> = Object.fromEntries(Object.entries(WITH_BARS).map(([a, b]) => [b, a]));
    const base = BASE[look.markup] ?? look.markup;
    const bars = look.markup in BASE;
    const SUB: [string, string][] = [["safe", tr("panel.plain")], ["color", tr("panel.colored")], ["marker", tr("panel.margin_marks")]];
    const PAIRS: [string, string, string][] = [
      ["#1347ae", "#bb1b1b", tr("panel.blue_red")], ["#15803d", "#b91c1c", tr("panel.green_red")], ["#0072b2", "#d55e00", tr("panel.colorblind_safe")], ["#7e22ce", "#6b7280", tr("panel.purple_gray")],
    ];
    const seg = (key: "markup" | "subtype", opts: [string, string][]) =>
      html`<div class="opts">${opts.map(([v, t]) => html`<button data-k="${key}" data-v="${v}" aria-pressed="${(key === "markup" ? base : look[key]) === v}">${t}</button>`)}</div>`;
    const canBars = base in WITH_BARS;
    const deco = (add: boolean) => {
      const c = add ? look.add_color : look.del_color;
      if (look.markup === "invisible" && !add) return "display:none";
      const strike = !add && /^(underline|fontstrike|culinechbar)$/.test(look.markup);
      const line = add && /^(underline|culinechbar)$/.test(look.markup) ? `text-decoration: underline wavy ${c}; text-underline-offset: 3px;` : "";
      return `color:${c};${strike ? `text-decoration: line-through ${c};` : ""}${line}${look.markup === "bold" && add ? "font-weight:700;" : ""}`;
    };
    el.replaceChildren(html`<h4>${tr("panel.style")}</h4>${seg("markup", MARKUP)}<div class="row bars"><span>${tr("panel.change_bars_margin")}</span><button data-bars="1" role="switch" aria-checked="${bars}" aria-pressed="${bars}" disabled="${!canBars}" title="${canBars ? null : tr("panel.not_available_with_this")}">${bars ? tr("panel.on") : tr("panel.off")}</button></div><h4>${tr("panel.colours")}</h4><div class="opts">${PAIRS.map(([a, d, t]) => html`<button class="pair" data-pair="${a},${d}" aria-pressed="${look.add_color === a && look.del_color === d}"><i style="background:${a}"></i><i style="background:${d}"></i>${t}</button>`)}</div><div class="row"><span>${tr("panel.added")}</span><input type="color" data-c="add_color" value="${look.add_color}"><span>${tr("panel.deleted")}</span><input type="color" data-c="del_color" value="${look.del_color}"></div><h4>${tr("panel.mode")}</h4>${seg("subtype", SUB)}<div class="sample" style="${bars ? `box-shadow: inset 3px 0 0 ${look.add_color}; padding-inline-start: 12px` : null}">${tr("panel.results_are")} <span style="${deco(false)}">good</span> <span style="${deco(true)}">excellent</span>.</div><div class="foot"><small>${tr("panel.same_as_latexdiff_s")}</small><button data-reset="1">${tr("panel.reset")}</button></div>`);
    el.className = "menu diffset on";
    const set = (l: Partial<DiffLook>) => {
      const next = { ...look, ...l };
      change?.(next);
      this.diffSettings(next, change, defaults);
    };
    el.onclick = (e) => {
      const b = (e.target as HTMLElement).closest<HTMLElement>("button");
      if (!b) return;
      if (b.dataset.reset && defaults) return set(defaults);
      if (b.dataset.pair) {
        const [a, d] = b.dataset.pair.split(",");
        return set({ add_color: a, del_color: d });
      }
      // (a style picked keeps the bars where it can have them)
      if (b.dataset.bars) return canBars && set({ markup: bars ? base : WITH_BARS[base] });
      if (b.dataset.k === "markup") return set({ markup: bars && b.dataset.v! in WITH_BARS ? WITH_BARS[b.dataset.v!] : b.dataset.v! });
      if (b.dataset.k) set({ [b.dataset.k]: b.dataset.v } as Partial<DiffLook>);
    };
    el.onchange = (e) => {
      const i = e.target as HTMLInputElement;
      if (i.dataset.c) set({ [i.dataset.c]: i.value } as Partial<DiffLook>);
    };
  }

  /** Between the first paint and instant typing (since when); the status says so, or the corner where there is no bar. */
  private warm: { since: number } | null = null;
  private warmTimer?: ReturnType<typeof setInterval>;
  /** Startup: the first paint is in, instant typing still being prepared (the time going); then "ready", briefly. */
  warmup(w: { state: "preparing" | "ready"; since?: number; slow?: boolean }): void {
    clearInterval(this.warmTimer);
    if (w.state === "ready") {
      this.warm = null;
      this.renderStatus();
      if (!this.ownBar) this.toast("warm", { title: tr("panel.instant_typing_ready"), pct: null, ms: 2500 });
      return;
    }
    this.warm = { since: w.since ?? Date.now() };
    const tick = () => {
      this.renderStatus();
      if (this.ownBar || !this.warm) return;
      const s = Math.round((Date.now() - this.warm.since) / 1000);
      this.toast("warm", { title: tr("panel.preparing_instant_typing"), detail: w.slow ? tr("panel.seconds_edits_slower", { s }) : `${s} s`, pct: null });
    };
    tick();
    this.warmTimer = setInterval(tick, 1000);
  }

  /** The last build's numbers, as the session says them: a line, and the lines behind it. */
  private lat: { summary: string; details?: string } | null = null;

  latency(summary: string, details?: string): void {
    this.lat = { summary, details: details ?? this.lat?.details };
    if (!this.$("#m-time").hidden) this.timing();
  }

  /**
   * This opening's steps as the sheet said them (the project read, the
   * packages, the format, typesetting), each with the time it was up, from
   * the first step to the first page on screen (`ms`, then closed): the
   * first build's time as the writer waited for it, not the engine's part.
   */
  private walk: { since: number; parts: [string, number][]; now?: string; at: number; ms?: number } | null = null;

  /** The tab's hidden time so far, and since when it is hidden now (null: shown). */
  private hiddenMs = 0;
  private hiddenSince: number | null = typeof document !== "undefined" && document.hidden ? performance.now() : null;

  /**
   * A clock that stops while the tab is hidden: the wait to the first page is the writer's, and a tab
   * not on screen (a browser's restored tabs, one behind another) paints nothing till it is looked at:
   * "First page · 423 s", "Reading the project 423 s", for a page drawn in 101 ms once the tab was shown.
   */
  private shownNow(): number {
    const now = performance.now();
    return now - this.hiddenMs - (this.hiddenSince !== null ? now - this.hiddenSince : 0);
  }

  /** The opening's step is now `what` (a step of the sheet's). */
  private walkTo(what: string): void {
    const now = this.shownNow();
    const w = (this.walk ??= { since: now, parts: [], at: now });
    if (w.ms !== undefined) return;
    const step = what === this.words.steps[1] ? what : what === this.words.steps[2] ? (this.making ? tr("panel.preparing_format") : what) : this.words.steps[0];
    if (step === w.now) return;
    this.walkAdd(now);
    (w.now = step), (w.at = now);
  }

  /** The step up until `now` counted (a step seen again adds to its first time). */
  private walkAdd(now: number): void {
    const w = this.walk!;
    if (!w.now) return;
    const p = w.parts.find(([k]) => k === w.now);
    if (p) p[1] += now - w.at;
    else w.parts.push([w.now, now - w.at]);
  }

  /** The first page is on screen: the opening's time closed. */
  private walkEnd(): void {
    const w = this.walk;
    if (!w || w.ms !== undefined) return;
    const now = this.shownNow();
    this.walkAdd(now);
    w.now = undefined;
    w.ms = now - w.since;
  }

  /** The timing popover's first build: each step's time, as a bar, from opening to the first page. */
  private walkPart(): DocumentFragment | "" {
    const w = this.walk;
    if (!w || w.ms === undefined || !this.speed?.first) return "";
    const parts = w.parts.filter(([, ms]) => ms >= 1);
    // (its total is the head's, "First page · 124 s": said once)
    return html`<div class="row"><span class="k">${tr("panel.where_time_went")}</span><span class="v"></span>${bars(parts, 4)}</div>`;
  }

  /** The last build's parts as its host measured them (the watch's stats), in order, and work done alongside them (not in the build's time): [name, ms]. */
  private phases: { parts: [string, number][]; beside: [string, number][] } | null = null;

  /** The last build's parts (`parts` add up to its time; `beside`: done at the same time, said under the bar). */
  buildParts(parts: [string, number][], beside: [string, number][] = []): void {
    this.phases = { parts, beside };
    if (!this.$("#m-time").hidden) this.timing();
  }

  /** The timing popover's "Where the last build's time went": its parts as a bar, like the opening's. */
  private phasesPart(): DocumentFragment | "" {
    const p = this.phases;
    if (!p) return "";
    const parts = p.parts.filter(([, ms]) => ms >= 1);
    if (!parts.length) return "";
    const beside = p.beside.filter(([, ms]) => ms >= 1).map(([n, ms]) => `${n} ${dur(ms)}`).join(", ");
    return html`<div class="row"><span class="k">${tr("panel.where_last_build_s")}</span><span class="v"></span>${bars(parts, 4)}${beside ? html`<span class="note">${tr("panel.at_same_time", { what: beside })}</span>` : ""}</div>`;
  }

  /** The packages fetched since the project opened: how many, their bytes, and the time any was on its way (`since`: one is now). */
  private downloads: { n: number; bytes: number; ms: number; since?: number } = { n: 0, bytes: 0, ms: 0 };

  /** The timing popover's Downloads row: the packages' time, how many and their size; none fetched, none. */
  private downloadsPart(): DocumentFragment | "" {
    const d = this.downloads;
    if (!d.n && d.since === undefined) return "";
    const ms = d.ms + (d.since === undefined ? 0 : performance.now() - d.since);
    const size = d.bytes ? ` · ${d.bytes < 1e6 ? `${Math.max(1, Math.round(d.bytes / 1e3))} kB` : `${(d.bytes / 1e6).toFixed(1)} MB`}` : "";
    return html`<div class="row"><span class="k">${tr("panel.downloads")}</span><span class="v">${dur(ms)}</span><span class="note">${tr("panel.n_packages", { n: d.n })}${size}${d.since === undefined ? "" : tr("panel.more_downloading")}</span></div>`;
  }

  /** The first build's time and the edits' since (the watch's), for the popover's bars. */
  private times: { first?: number; edits: number[] } = { edits: [] };

  /** A build's time: the first (cold) one's, or an edit's: drawn as bars beside each other in the timing popover. */
  buildTime(ms: number, first: boolean, changed?: number): void {
    // (to the hundredth, as the timings' Build row has it (the session's latency text): rounded from there, the
    // status and that row say the same number (52.499968 ms: the status 52, the row's "52.50" 53))
    ms = Number(ms.toFixed(2));
    if (first) this.times = { first: ms, edits: [] };
    else this.times.edits.push(ms);
    const now = performance.now();
    // (the build a Rebuild asked for: said so, "Rebuilt · 120 ms", changed pages or not)
    this.built = { ms, at: now, first, changed, rebuilt: !first && this.rebuildAsked };
    this.rebuildAsked = false;
    // (builds back to back, as typing makes them: each is its own, so "Typesetting…" says only one that runs past 400 ms, never the run of them)
    if (this.buildSince) this.buildSince = now;
    if (this.prepSince) this.prepSince = now;
    // (a build that changed no page paints nothing: the status and the popover say it all the same)
    this.renderStatus();
    if (!this.$("#m-time").hidden) this.timing();
    this.emit();
  }

  /** The last build the host said (buildTime), painted or not; `joined`: the one before this tab joined (joinedLate). */
  private built?: { ms: number; at: number; first: boolean; joined?: boolean; changed?: number; rebuilt?: boolean };

  /**
   * What the status and the timing popover's head say: the newest of the
   * last paint (its time from the keystroke) and the last build (one that
   * changed no page paints nothing, and was not said before: grail's 7 s).
   */
  private latest(): { label: string; ms: number; first: boolean; still?: boolean } | undefined {
    const s = this.speed, b = this.built;
    // (the first page on screen, no build after the first since: the wait to it, opening to page. A first page
    // painted late, after an edit's build came (a slow first build), said "First page · 14 s" over the edit)
    if (s?.first && (!b || ((b.first || b.joined) && s.at > b.at))) return { label: tr("panel.first_page"), ms: s.ms, first: true };
    // (else the latest build, said as it came, whatever paint comes after it: one keystroke, one time (its paint
    // said keystroke to page a moment later, a second number), and its own word (a paint after a build that
    // changed no page said it "Built"). Keystroke to page is the timings' headline)
    if (b) {
      if (b.first || b.joined) return { label: b.first ? tr("panel.first_build") : tr("panel.last_build"), ms: b.ms, first: b.first };
      if (b.rebuilt) return { label: tr("panel.rebuilt"), ms: b.ms, first: false };
      if (b.changed === 0) return { label: tr("panel.up_date"), ms: b.ms, first: false, still: true };
      return { label: tr("panel.built"), ms: b.ms, first: false };
    }
    if (s) return { label: tr("panel.built"), ms: s.ms, first: false };
    return undefined;
  }


  /**
   * This tab joined `builds` builds in: `first` the first build's time for
   * the bars; the first build's paint was not this tab's, so its next is not
   * called one; `last` the last build's time, for the status and the popover's
   * head ("Last build", or "First build" if it was the only one).
   */
  joinedLate(first: number | undefined, builds: number, last?: { ms: number; cold: boolean }): void {
    if (first !== undefined && this.times.first === undefined) this.times.first = first;
    if (builds >= 1) this.paints = Math.max(this.paints, 1);
    if (last && !this.built) {
      this.built = { ms: last.ms, at: performance.now(), first: last.cold, joined: true };
      this.renderStatus();
      if (!this.$("#m-time").hidden) this.timing();
    }
  }

  /** The bars: the first build, the last edit, the edits' median, each as long as its time (the longest the full width; a short one at least a sliver). */
  private timeBars(): DocumentFragment | "" {
    const t = this.times;
    if (t.first === undefined || !t.edits.length) return "";
    const sorted = [...t.edits].sort((a, b) => a - b);
    const rows: [string, number, string][] = [
      [tr("panel.first_build"), t.first, "first"],
      [tr("panel.this_edit"), t.edits[t.edits.length - 1], "edit"],
      ...(t.edits.length > 2 ? [[tr("panel.median_edit"), sorted[sorted.length >> 1], "median"] as [string, number, string]] : []),
    ];
    const max = Math.max(...rows.map((r) => r[1]), 1e-3);
    const x = t.first / Math.max(t.edits[t.edits.length - 1], 1e-3);
    return html`<div class="tbars" role="img" aria-label="${tr("panel.first_build_this_edit", { first: dur(t.first), edit: dur(t.edits[t.edits.length - 1]) })}">${rows.map(([k, ms, c]) => html`<div class="tb"><span class="k">${k}</span><span class="track"><i class="${c}" style="width:${Math.max(0.6, (100 * ms) / max).toFixed(2)}%"></i></span><span class="v">${dur(ms)}</span></div>`)}${x >= 1.5 ? html`<div class="tb x">${tr("panel.times_faster_first", { x: x < 10 ? x.toFixed(1) : Math.round(x) })}</div>` : ""}</div>`;
  }

  /** The last build's parts as the session lists them: [what, how long]. */
  private timingParts(): [string, string][] {
    return (this.lat?.details ?? "")
      .split("\n")
      .filter(Boolean)
      .map((l) => l.trim().split(/\s{2,}/))
      .map(([k, ...v]): [string, string] => [k ?? "", v.join(" ")]);
  }

  /** The timing popover: the last build's line, its parts as the session lists them, the last message. */
  private timing(): void {
    const el = this.$("#m-time");
    const parts = this.timingParts().map(([k, v]) => part(k, v));
    // (the headline: a first build's time, else keystroke to page as the session measured it, else the host's paint)
    const l = this.latest();
    const e2e = parts.find((p) => p.key === "keystroke→page")?.ms ?? l?.ms;
    const head = !l ? (e2e !== undefined ? [tr("panel.keystroke_page"), e2e] : null) : l.first || l.label !== "Built" ? [l.label, l.ms] : [tr("panel.keystroke_page"), e2e ?? l.ms];
    const rows = parts.map((p) => html`<div class="row"><span class="k">${p.label}</span><span class="v">${p.value}</span>${p.split?.length ? bars(p.split) : ""}${p.note ? html`<span class="note">${p.note}</span>` : ""}</div>`);
    // (the last page drawn: its time as a bar like the build's parts, the watch's probe and draw, the transfer, the decode)
    const strips = framePart(this.$("#stripsline").dataset.frame);
    el.replaceChildren(html`${head ? html`<div class="head"><span>${String(head[0])}</span><b>${dur(head[1] as number)}</b></div>` : html`<div class="head"><span>${tr("panel.no_build_yet")}</span></div>`}${this.walkPart()}${this.phasesPart()}${this.timeBars()}${this.downloadsPart()}${rows}${strips}<div class="foot"></div><div class="foot msg${this.msgErr ? " err" : ""}"></div><button type="button" class="reportbtn copydbg">${tr("panel.copy_debug_info")}</button>`);
    // (Copy debug info always here, and in ⋯: a host that hides ⋯ (Overleaf) has this popover, from
    // the status's click, or the problems' "Build timings…" where the status names errors, and a
    // start under way, stuck or failed has nothing else to give)
    el.querySelector<HTMLButtonElement>(".copydbg")?.addEventListener("click", (e) => {
      e.stopPropagation();
      const b = e.currentTarget as HTMLButtonElement;
      void this.debugInfo()
        .then((t) => navigator.clipboard.writeText(t))
        .then(() => (b.textContent = tr("panel.copied")), () => (b.textContent = tr("panel.couldn_t_copy")));
    });
    // (the summary line only when there are no parts to say it)
    el.querySelector(".foot")!.textContent = parts.length || this.walk?.ms !== undefined ? "" : (this.lat?.summary ?? "");
    el.querySelector(".msg")!.textContent = this.msgText;
  }

  /**
   * The timing popover's numbers as plain text, for a bug report or a chat:
   * the host's lines (version, engine, files), the last build's head and
   * parts as the session or the watch said them, the first page's steps,
   * the downloads, the last page drawn, and this machine.
   */
  private async debugInfo(): Promise<string> {
    const out: string[] = [...((await this.ev.onDebugInfo?.().catch(() => [])) ?? [])];
    // (the last build's problems, as the bar's count and its list have them)
    if (this.lastStatus) {
      const ds = this.lastStatus.diagnostics ?? [];
      const n = (sev: string) => ds.filter((d) => d.severity === sev).length;
      const say = (k: number, w: string) => `${k} ${w}${k === 1 ? "" : "s"}`;
      out.push(`problems: ${say(n("error"), "error")}, ${say(n("warning"), "warning")}${n("info") ? `, ${say(n("info"), "note")}` : ""}`);
    }
    const l = this.latest();
    if (l) out.push(`${l.label}: ${dur(l.ms)}`);
    if (this.lat?.summary) out.push(this.lat.summary);
    for (const line of (this.lat?.details ?? "").split("\n").filter(Boolean)) out.push(`  ${line.trim()}`);
    const w = this.walk;
    if (w?.ms !== undefined) out.push(`opening to first page ${dur(w.ms)}: ${w.parts.map(([n, ms]) => `${n.toLowerCase()} ${dur(ms)}`).join(", ")}`);
    const d = this.downloads;
    if (d.n) out.push(`downloads: ${d.n} packages, ${(d.bytes / 1e6).toFixed(1)} MB, ${dur(d.ms)}`);
    const t = this.times;
    if (t.first !== undefined) out.push(`first build ${dur(t.first)}${t.edits.length ? `; edits ${t.edits.length}, last ${dur(t.edits[t.edits.length - 1])}, median ${dur([...t.edits].sort((a, b) => a - b)[t.edits.length >> 1])}` : ""}`);
    const f = this.$("#stripsline").dataset.frame;
    if (f) out.push(`last page drawn: ${frameText(f)}`);
    out.push(await machineLine());
    return out.join("\n") + "\n";
  }

  /** The last message (connected, files read, a debug check's result), shown in the timing popover. */
  private msgText = "";
  private msgErr = false;

  /**
   * The status's message (in its popover); `shown`: the answer to something
   * the user did (Clear cache, a toggle), so a note in the corner says it
   * too, for a few seconds, or until clicked away if it is an error.
   */
  msg(t: string, err = false, shown = false): void {
    this.msgText = t;
    this.msgErr = err;
    if (!this.$("#m-time").hidden) this.timing();
    if (shown) this.toast("msg", { title: t, pct: null, icon: err ? "warning" : "info", err, ms: err ? undefined : 4000 });
  }

  /**
   * `t` went wrong. Before any page, a card says so; `next`: what happens now
   * in the host's own words (its note, in place of openFailed's) and a button
   * that tries again at once (a host whose start goes on by itself when it
   * can: Overleaf's, at the next edit).
   */
  error(t: string, next?: { title?: string; note: string; again: () => void }): void {
    this.msg(t, true);
    // (before any page: a card says it stopped, and why, not "Reading" forever)
    if (!this.last && !this.pkgBusy) {
      const card = this.card();
      card.querySelector("h3")!.textContent = next?.title ?? tr("panel.couldn_t_open_project");
      card.querySelector(".note")!.textContent = next?.note ?? this.words.openFailed;
      card.querySelector(".count")!.textContent = t;
      if (next) {
        const b = document.createElement("button");
        b.className = "reportbtn";
        b.textContent = tr("panel.try_again");
        b.onclick = () => ((b.disabled = true), next.again());
        card.append(b);
      }
      if (this.ev.onReport) {
        const b = document.createElement("button");
        b.className = "reportbtn";
        b.textContent = tr("panel.report_problem");
        b.onclick = () => void this.report();
        card.append(b);
      }
      return;
    }
    // (with pages: in the corner, a while; a report a click away)
    this.toast("msg", { title: tr("panel.something_went_wrong"), detail: t, pct: null, icon: "error", err: true, ms: 8000 });
    if (this.ev.onReport) {
      const el = this.$("#toast");
      el.style.cursor = "pointer";
      el.title = tr("panel.click_create_debug_report");
      el.onclick = () => ((el.onclick = null), (el.style.cursor = ""), (el.title = ""), void this.report());
    }
  }

  check(r: { ok: boolean; ms: number; mismatch?: string }): void {
    if (r.ok) this.msg(tr("panel.incremental_fresh_build_ms", { ms: r.ms.toFixed(1) }));
    else this.error(`✗ mismatch vs fresh build: ${r.mismatch}`);
  }

  files(names: string[], _skipped: string[], took: string): void {
    this.msg(tr("panel.read_files_took", { n: names.length, took }));
  }

  /**
   * The main files to pick from (Settings' Main file), and the one built.
   * `ask`: the host has no main file chosen for this project yet (its first
   * build, on a guess): a strip over the pages asks which file it is, the
   * guess picked, until it is answered (picked, kept, or dismissed: the
   * guess kept). With one .tex file there is nothing to ask.
   */
  mains(names: string[], main: string | null, ask?: boolean): void {
    this.mainFiles = { names, main };
    this.anim?.rename?.(this.docShown());
    if (ask !== undefined) this.mainAsk = ask;
    this.renderMainAsk();
    if (!this.$("#settings").hidden) void this.settings(true);
  }
  private mainAsk = false;

  /** A main-file picker: the .tex files, the one built selected; a pick is the host's (onMain) and ends the ask. */
  private mainSelect(): HTMLSelectElement {
    const sel = document.createElement("select");
    sel.className = "mainsel";
    sel.setAttribute("aria-label", tr("panel.main_file"));
    const { names, main } = this.mainFiles;
    for (const n of names) sel.add(new Option(n, n, false, n === main));
    sel.onchange = () => this.mainAnswered(sel.value);
    return sel;
  }

  /** The main file answered (`m`, kept for the project by the host): the ask gone, the file built if it is another. */
  private mainAnswered(m: string): void {
    this.mainAsk = false;
    this.renderMainAsk();
    this.ev.onMain(m);
  }

  /** The strip asking for the main file, while the host asks and there is more than one to pick from. */
  private renderMainAsk(): void {
    const el = this.$("#mainask");
    const on = this.mainAsk && this.mainFiles.names.length > 1 && !!this.mainFiles.main;
    el.classList.toggle("on", on);
    this.placeStrips();
    if (!on) return void el.replaceChildren();
    const keep = document.createElement("button");
    keep.type = "button";
    keep.className = "keep";
    keep.textContent = tr("panel.yes_build");
    keep.onclick = () => this.mainAnswered(this.mainFiles.main!);
    el.replaceChildren(html`<span class="q">${tr("panel.main_file")}</span>`, this.mainSelect(), keep, html`<span class="why">${tr("panel.phitex_chose_this_file")}</span>`);
  }
  private mainFiles: { names: string[]; main: string | null } = { names: [], main: null };

  /** The document's main file as the host names it, where it has no Main file to pick (the watch): the openings that show it (a prompt's, a title bar's). */
  docName(name: string): void {
    this.doc = name;
    this.anim?.rename?.(this.docShown());
  }
  /** The main file's name as an opening shows it (a title bar's, a prompt's). */
  private docShown(): string {
    return (this.mainFiles.main ?? this.doc ?? "document.tex").split("/").pop()!;
  }
  private doc: string | null = null;

  /** What's new (the host's news, `text` as plain lines), in a dialog over the pages, with the new features' tips a click away. */
  news(version: string, text: string): void {
    const box = this.$("#logview"), pre = this.$("#logtext");
    box.querySelector("header")!.firstChild!.textContent = tr("panel.what_s_new_2", { version });
    pre.textContent = text;
    let b = box.querySelector<HTMLButtonElement>("#newstips");
    if (!b) {
      b = document.createElement("button");
      b.id = "newstips";
      b.className = "btn";
      b.textContent = tr("panel.show_me_new_features");
      b.onclick = () => ((box.hidden = true), this.tips("fresh"));
      box.append(b);
    }
    b.hidden = false;
    box.hidden = false;
    box.querySelector<HTMLElement>("[data-close]")?.focus();
  }

  /** The last build's log (the host's), in a dialog over the pages. */
  private async showLog(): Promise<void> {
    const box = this.$("#logview"), pre = this.$("#logtext");
    pre.textContent = tr("panel.reading_log");
    box.querySelector("header")!.firstChild!.textContent = tr("panel.build_log");
    const nb = box.querySelector<HTMLElement>("#newstips");
    if (nb) nb.hidden = true;
    box.hidden = false;
    // (the focus in the dialog: Esc reaches the panel's keys and closes it, the menu that opened it being gone)
    box.querySelector<HTMLElement>("[data-close]")?.focus();
    const text = await this.ev.onLog?.().catch((e: unknown) => tr("panel.couldn_t_read_log", { error: e instanceof Error ? e.message : String(e) }));
    pre.textContent = text ?? tr("panel.no_log_yet_first");
  }

  private redraw(): void {
    this.laidScale = this.scale();
    this.viewer?.redraw();
    // (the pages' heights changed with the zoom: the marks along the scroll with them)
    if (this.viewer) requestAnimationFrame(() => this.drawScrollMarks());
  }

  /** The zoom every page box was last laid out at (redraw). */
  private laidScale = 0;
  /** A column's handle being dragged: the stage's width when it began (the pages shown scaled till it ends). */
  private colDrag: { w0: number } | null = null;
  private fitFrame = 0;
  /**
   * The stage changed size (a column opened, closed or resized, the window): every page box laid
   * out again at the one zoom it now gives, once a frame, when that zoom moved. A redraw made at
   * once, before the stage's new size was read (a column closed), laid every box out at the old
   * width; pages drawn after it took the new one: page 13 narrower and indented over page 14.
   * Never during a column's drag: that is one redraw at its end.
   */
  private fitPages(): void {
    if (this.colDrag || this.fitFrame) return;
    this.fitFrame = requestAnimationFrame(() => {
      this.fitFrame = 0;
      if (!this.colDrag && this.viewer?.pages && Math.abs(this.scale() - this.laidScale) > 1e-4) this.redraw();
    });
  }

  /** The page box, for the page in view. */
  private nav(): void {
    const n = this.viewer.pages;
    const k = this.at;
    const pg = this.$<HTMLInputElement>("#pgin");
    if (this.root.activeElement !== pg) pg.value = n ? String(k + 1) : "–";
    this.$("#pgn").textContent = String(n);
    // (as wide as the count's digits, the most it can say, three at least:
    // as a build streams its pages the count grows, and the buttons beside
    // it moved under the pointer, a click on Compare at page 9 landing
    // beside it at page 15)
    pg.style.width = `${Math.max(3, String(n || 1).length) + 1.6}ch`;
    queueMicrotask(() => this.emit());
  }

  /** The pages there are, by hash (the viewer draws the changed ones it shows). */
  layout(hashes: string[], previews?: ReadonlySet<string>): void {
    this.pageHashes = hashes;
    this.$("#empty").hidden = true;
    this.$("#stage").classList.remove("stale");
    this.viewer.layout(hashes, previews);
    // (the sheet up: on the first page's box now that it has one)
    this.fitSheet();
    requestAnimationFrame(() => this.bylinePlace());
    if (this.at >= hashes.length) this.at = Math.max(0, hashes.length - 1);
    if (hashes.length) this.sheetDown();
    this.nav();
    // (a fast build's problems reach the view before its pages do: their
    // underlines, looked up on no page, are looked up again on these; the
    // same pages as before are not)
    if (this.culpritDiags.length) void this.underline(this.culpritDiags);
  }

    /** The editor to a page's source (a double-click on it). */
  goto(file: string, from: number, to: number, focus?: boolean): void {
    this.ev.onGotoRange?.(file, from, to, focus);
  }

  /** The editor's selection on the pages ([] clears). */
  marks(marks: { k: number; boxes: [number, number, number, number][] }[]): void {
    this.viewer.marks(marks);
  }

  /** Collaborators' cursors on the pages ([] clears). */
  others(marks: { k: number; boxes: [number, number, number, number][]; label: string; hue: number; file?: string; pos?: number }[]): void {
    this.viewer.others(marks);
  }

  /** The debug report, shown whole before it is copied or emailed. */
  async report(): Promise<void> {
    const text = (await this.ev.onReport?.()) ?? "";
    const box = this.$("#report");
    this.$<HTMLTextAreaElement>("#reporttext").value = text;
    box.hidden = false;
    const copy = () => navigator.clipboard.writeText(text).catch(() => this.$<HTMLTextAreaElement>("#reporttext").select());
    this.$("#reportcopy").onclick = () => void copy().then(() => (this.$("#reportcopy").textContent = tr("panel.copied")));
    const mail = this.$("#reportmail");
    mail.hidden = !REPORT_TO;
    // (a mailto body is short in most mail apps: the report goes by the clipboard, pasted)
    mail.onclick = () =>
      void copy().then(() => {
        const body = tr("panel.please_paste_debug_report");
        window.open(`mailto:${REPORT_TO}?subject=${encodeURIComponent("PhiTeX Instant debug report")}&body=${encodeURIComponent(body)}`);
      });
    this.$("#reportclose").onclick = () => (box.hidden = true);
  }

    /** Highlight `boxes` on page `k` (the source the editor is at). */
  mark(k: number, boxes: [number, number, number, number][], scroll = true): void {
    this.viewer.mark(k, boxes, scroll);
  }

  page(img: PageImage | null, k: number, n: number, hash?: string | null): void {
    if (!img) {
      // (nothing new to show: the pages shown stay as they are; see stale())
      if (!this.last && !this.anim) {
        const empty = this.$("#empty");
        empty.textContent = n ? tr("panel.this_page_empty") : tr("panel.no_pages_yet");
        empty.hidden = false;
      }
      if (this.lastStatus) this.stale({ ...this.lastStatus, pages: n });
      return;
    }
    this.last = img;
    this.drewOnce = true;
    this.walkEnd();
    this.$("#empty").hidden = true;
    // (a page of the last complete render drawn again (the pages laid out again at a new width, a sharper
    // drawing) is no build's new page: the strip stays while the last build has none)
    if (this.lastStatus?.pages !== 0) this.$("#stage").classList.remove("stale");
    this.$("#stage").classList.toggle("fit", (this.zoomNow ?? this.prefs.zoom) === "fit");
    // (a view with no layout yet: this page's slots, up to it)
    if (this.viewer.pages <= k) this.viewer.layout(Array.from({ length: Math.max(n, k + 1) }, (_, i) => (i === k && hash) || `?${i}`));
    this.viewer.set(k, img, hash ?? null);
    this.sheetDown();
    this.renderStatus();
    this.nav();
  }
}

export type DarkPdf = "off" | "on" | "theme";

/** The pages' colours (Settings' Page colours): as printed, a preset, or the user's. */
export type PageColours = "paper" | "sepia" | "dark" | "contrast" | "custom";
/** Each preset's page and text colours. */
export const PAGE_COLOURS: Record<"sepia" | "dark" | "contrast", [page: string, text: string]> = {
  sepia: ["#f4ecd8", "#5b4636"],
  dark: ["#1e1f22", "#d4d4d4"],
  contrast: ["#000000", "#ffffff"],
};

/** The packages a first build downloaded, said under its step ("" when all were kept on this machine: none to count). */

/** The loading animation: PhiTeX's opening, a Windows 98 setup dialog, or none. */
export type { OpeningLook } from "./openings/index.ts";

/** A long detail (an engine's dump) folded under `label`, opened on a click. */
function foldedDetail(text: string, label: string): HTMLElement {
  const d = document.createElement("details");
  d.className = "folded";
  const sum = document.createElement("summary");
  sum.textContent = label;
  const pre = document.createElement("pre");
  pre.className = "detail";
  pre.textContent = text;
  d.append(sum, pre);
  return d;
}

/** A package source worth naming: not empty, nor a placeholder. */
function known(source: string | undefined): boolean {
  return !!source && source !== "none";
}

/** How much of a long line the tip shows each side of its culprit (characters). */
const TIP_AROUND = 36;

/**
 * An underline's tip: the message, with the culprit after it when it is a
 * command the message does not name ("Undefined control sequence \pau");
 * then the line as TeX read it, the culprit marked (cut round it when
 * long), and file:line.
 */
function culpritTip(p: { file: string; message: string; line: number | null; excerpt: Problem["excerpt"] }, click = tr("panel.click_go_there")): HTMLElement {
  const ex = p.excerpt;
  const chars = ex ? [...ex.text] : [];
  const culprit = ex ? chars.slice(ex.start, ex.start + ex.len).join("").trim() : "";
  const named = /^\\[A-Za-z@]+\*?$|^\\.$/.test(culprit) && !p.message.includes(culprit);
  let excerpt: DocumentFragment | string = "";
  if (ex && culprit) {
    const from = Math.max(0, ex.start - TIP_AROUND), to = Math.min(chars.length, ex.start + ex.len + TIP_AROUND);
    const a = (from > 0 ? "…" : "") + chars.slice(from, ex.start).join("").trimStart();
    const b = chars.slice(ex.start, ex.start + ex.len).join("");
    const c = chars.slice(ex.start + ex.len, to).join("").trimEnd() + (to < chars.length ? "…" : "");
    excerpt = html`<pre class="ex">${a}<mark>${b}</mark>${c}</pre>`;
  }
  const where = `${p.file.split("/").pop()}${p.line ? `:${p.line}` : ""}`;
  return html`<div class="txt"><div>${p.message}${named ? html` <code>${culprit}</code>` : ""}</div>${excerpt}<div class="at">${where} · ${click}</div></div>`.firstElementChild as HTMLElement;
}
