// The build's errors and warnings over the pages, as the dev servers of
// web frameworks show theirs: a panel that opens by itself when a build
// ends with errors, each error with its place (a click opens the source),
// the line as TeX read it with the culprit marked, the macros it was in,
// and TeX's help. Host-neutral: the host gives the items (snippet::json's,
// the `diagnostics` event's) and what opening a place does.

import { html } from "./html.ts";
import { tr } from "./i18n/index.ts";
/** One diagnostic, as `snippet::json` writes it. */
export interface Problem {
  severity: "fatal" | "error" | "warning" | "note";
  code: string;
  message: string;
  notes: string[];
  help: string[];
  suggestions: string[];
  file: string | null;
  line: number | null;
  col: number | null;
  /** The culprit's bytes in `file` (the engine's problems): its boxes on the pages, PreviewSession.boxesOf. */
  range?: [number, number];
  /** The line as far as TeX read it and after, the culprit at [start, start+len) (characters). */
  excerpt: { text: string; start: number; len: number } | null;
  /** The macros it happened in, innermost first. */
  context: { name: string; before: string; after: string }[];
  /** The files it was included from. */
  included: { file: string; line: number }[];
  box: { lines: [number, number]; amount: number; excerpt: string } | null;
}


/** Errors (fatal ones too) and warnings, counted. */
export function counts(items: Problem[]): { errors: number; warnings: number } {
  let errors = 0, warnings = 0;
  for (const p of items) {
    if (p.severity === "error" || p.severity === "fatal") errors++;
    else if (p.severity === "warning") warnings++;
  }
  return { errors, warnings };
}

export class Problems {
  private el: HTMLElement;
  private items: Problem[] = [];
  /** The errors last closed by hand: not opened again until they change. */
  private dismissed = "";
  private open: (file: string, line: number, col: number) => void;

  constructor(root: HTMLElement, open: (file: string, line: number, col: number) => void) {
    this.open = open;
    this.el = document.createElement("div");
    this.el.className = "phx-problems";
    this.el.hidden = true;
    this.el.setAttribute("role", "dialog");
    this.el.setAttribute("aria-label", tr("problems.build_problems"));
    root.append(this.el);
    this.el.addEventListener("click", (e) => {
      const t = e.target as HTMLElement;
      const at = t.closest<HTMLElement>("[data-file]");
      if (at) {
        e.preventDefault();
        this.open(at.dataset.file!, Number(at.dataset.line) || 1, Number(at.dataset.col) || 1);
        return;
      }
      if (t.closest(".phx-close") || t === this.el) this.close();
    });
  }

  get shown(): boolean {
    return !this.el.hidden;
  }

  /** A build's diagnostics: the panel opens by itself if it has errors not closed before. */
  set(items: Problem[]): void {
    this.items = items;
    const key = JSON.stringify(items.filter((p) => p.severity === "error" || p.severity === "fatal").map((p) => [p.message, p.file, p.line]));
    if (!key || key === "[]") {
      this.dismissed = "";
      if (!this.items.length) this.el.hidden = true;
      else if (this.shown) this.render();
      return;
    }
    if (key !== this.dismissed) this.show();
    else if (this.shown) this.render();
  }

  show(): void {
    this.render();
    this.el.hidden = false;
  }

  /** Closed by hand: these errors stay closed until they change. */
  close(): void {
    const errs = this.items.filter((p) => p.severity === "error" || p.severity === "fatal");
    this.dismissed = JSON.stringify(errs.map((p) => [p.message, p.file, p.line]));
    this.el.hidden = true;
  }

  toggle(): void {
    if (this.shown) this.close();
    else this.show();
  }

  private render(): void {
    const { errors, warnings } = counts(this.items);
    const head = html`<header><b>${errors ? tr("problems.n_errors", { n: errors }) : tr("problems.no_errors")}</b>${warnings ? ` · ${tr("problems.n_warnings", { n: warnings })}` : ""}<button type="button" class="phx-close" aria-label="${tr("problems.close")}">Esc</button></header>`;
    // (errors first, then warnings, then notes: each in the order TeX met them)
    const rank = { fatal: 0, error: 0, warning: 1, note: 2 } as const;
    const sorted = [...this.items].sort((a, b) => rank[a.severity] - rank[b.severity]);
    this.el.replaceChildren(html`<div class="phx-card">${head}<ol>${sorted.map((p) => item(p))}</ol><footer>${tr("problems.click_location_open_editor")}</footer></div>`);
  }
}

function place(file: string, line: number | null, col: number | null, text?: string): DocumentFragment {
  return html`<a href="#" class="phx-place" data-file="${file}" data-line="${Number(line) || 1}" data-col="${Number(col) || 1}">${text ?? `${file}${line ? `:${line}` : ""}${col ? `:${col}` : ""}`}</a>`;
}

/** One problem's card, an <li> (the CLI's panel, and the Overleaf-style panel's diagnostics drawer). */
export function problemNode(p: Problem): DocumentFragment {
  return item(p);
}

/** A problem as diagnostics.ts's Diagnostic, the whole problem kept for the drawer to show. */
export function asDiagnostic(p: Problem): { severity: "error" | "warning" | "info"; code: string; message: string; file?: string; line?: number; problem: Problem } {
  // (from the wire: what a sender left out, empty, so one short item never stops the view)
  p = Object.assign({ notes: [], help: [], suggestions: [], file: null, line: null, col: null, excerpt: null, context: [], included: [], box: null }, p);
  const severity = p.severity === "fatal" || p.severity === "error" ? "error" : p.severity === "warning" ? "warning" : "info";
  return { severity, code: p.code, message: p.message, file: p.file ?? undefined, line: p.line ?? undefined, problem: p };
}

function item(p: Problem): DocumentFragment {
  // (a class name: only the four known)
  const sev = p.severity === "fatal" ? "error" : p.severity === "warning" || p.severity === "note" ? p.severity : "error";
  let ex: DocumentFragment | "" = "";
  if (p.excerpt) {
    const chars = [...p.excerpt.text];
    const a = chars.slice(0, p.excerpt.start).join("");
    const b = chars.slice(p.excerpt.start, p.excerpt.start + p.excerpt.len).join("");
    const c = chars.slice(p.excerpt.start + p.excerpt.len).join("");
    ex = html`<pre class="phx-excerpt">${p.line ? html`<span class="phx-ln">${Number(p.line)} │ </span>` : ""}${a}<mark>${b}</mark>${c}</pre>`;
  }
  const ctx = p.context.length
    ? html`<details class="phx-ctx"><summary>in ${p.context.map((m, i) => [i ? " ← " : "", html`<code>${m.name}</code>`])}</summary>${p.context.map((m) => html`<pre><b>${m.name}</b> ${m.before}<mark>‸</mark>${m.after}</pre>`)}</details>`
    : "";
  const inc = p.included.length ? html`<div class="phx-inc">${tr("problems.included_from")} ${p.included.map((i, k) => [k ? tr("problems.list_sep") : "", place(i.file, i.line, 1)])}</div>` : "";
  const box = p.box ? html`<pre class="phx-excerpt">${p.box.excerpt}</pre>` : "";
  const list = (cls: string, xs: string[]) => (xs.length ? html`<ul class="${cls}">${xs.map((x) => html`<li>${x}</li>`)}</ul>` : "");
  return html`<li class="phx-${sev}"><div class="phx-msg"><span class="phx-sev">${String(p.severity)}</span>${p.code ? html`<code class="phx-code">${p.code}</code>` : ""}<span>${p.message}</span></div>${p.file ? html`<div class="phx-where">${place(p.file, p.line, p.col)}</div>` : ""}${ex}${box}${list("phx-notes", p.notes)}${ctx}${inc}${list("phx-help", [...(p.help.length ? [p.help.join(" ").replace(/\s+/g, " ").trim()] : []), ...p.suggestions])}</li>`;
}

/** The problems' CSS, in the panel's tokens (print.ts), with fallbacks for a page without them (the modal Problems). */
export const PROBLEMS_CSS = `
.phx-problems { position: fixed; inset: 0; z-index: 10; background: rgb(0 0 0 / 45%); overflow: auto; padding: 48px 16px; }
.phx-card { max-width: 900px; margin: 0 auto; background: var(--ph-menu, #fff); color: var(--ph-fg, #1b222c); border-radius: var(--ph-radius, 4px);
  font: 13px/1.45 var(--ph-font, "Noto Sans", system-ui, sans-serif); }
.phx-card header { display: flex; align-items: baseline; gap: 10px; padding: 12px 16px 10px; border-bottom: 1px solid var(--ph-border, #e7e9ee); font-weight: 600; }
.phx-close { margin-inline-start: auto; background: none; color: var(--ph-fg2, #495365); border: 1px solid var(--ph-border, #e7e9ee); border-radius: var(--ph-radius, 4px);
  padding: 1px 8px; font: inherit; font-size: 12px; cursor: pointer; }
.phx-card ol { list-style: none; margin: 0; padding: 0; }
.phx-card li { padding: 9px 14px 10px; border-bottom: 1px solid var(--ph-border, #e7e9ee); border-inline-start: 3px solid var(--sev, var(--ph-fg2, #495365)); }
.phx-card li.phx-error { --sev: var(--ph-danger, #b83a33); }
.phx-card li.phx-warning { --sev: var(--ph-warning, #8f5514); }
.phx-card li.phx-note { --sev: var(--ph-info, #366cbf); }
.phx-msg { display: flex; flex-wrap: wrap; align-items: baseline; gap: 8px; font-weight: 600; }
.phx-sev { display: none; }
.phx-code { color: var(--ph-fg2, #495365); font: 400 12px ui-monospace, monospace; }
.phx-where { margin-top: 2px; font-size: 12px; }
.phx-place { color: var(--ph-link, #366cbf); text-decoration: none; }
.phx-place:hover { text-decoration: underline; }
.phx-excerpt, .phx-ctx pre { margin: 6px 0 0; padding: 0; overflow-x: auto; scrollbar-width: thin; scrollbar-color: var(--ph-border, #c9ced8) transparent; font: 12px/1.45 ui-monospace, "DejaVu Sans Mono", monospace; white-space: pre;
  color: var(--ph-fg2, #495365); background: none; }
.phx-excerpt mark, .phx-ctx mark { background: none; color: var(--sev, var(--ph-danger, #b83a33)); text-decoration: underline wavy; text-underline-offset: 3px; }
.phx-ln { opacity: .6; }
.phx-notes, .phx-help { margin: 6px 0 0; padding-inline-start: 16px; color: var(--ph-fg2, #495365); white-space: pre-line; }
.phx-ctx { margin-top: 6px; color: var(--ph-fg2, #495365); }
.phx-ctx summary { cursor: pointer; }
.phx-inc { margin-top: 6px; color: var(--ph-fg2, #495365); font-size: 12px; }
.phx-card footer { padding: 10px 16px; color: var(--ph-fg2, #495365); font-size: 12px; }
`;
