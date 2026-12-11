// The document's contents beside the pages, from its PDF outline (its
// bookmarks: what hyperref makes of \chapter, \section and the rest), else
// from the entries LaTeX wrote to its .toc: a title clicked goes to its
// place, the section being read is marked as the pages scroll, and a part
// folds. Host-neutral: the host gives the items (the core's `outline`: the
// PDF's /Outlines, crates/output/render; else the .toc's, placed where the
// pages show each heading, crates/editor/live/src/toc.rs) and the viewer.

import { html } from "./html.ts";
import { tr } from "./i18n/index.ts";
/** An outline item: its title, its page (from 0), its page's number as the document prints it, its top in points (null: none), its children. */
export interface Entry {
  t: string;
  p: number | null;
  /** The page's printed number ("iv", "A-3": the PDF's page labels); absent: the page's place, from 1. */
  l?: string | null;
  y: number | null;
  k: Entry[];
}

export interface Place {
  /** Scroll to page `k`, `top` points from its top. */
  goToPlace(k: number, top: number | null): void;
}


export class Outline {
  private el: HTMLElement;
  /** The items in document order, flat, with their rows. */
  private flat: { e: Entry; row: HTMLElement }[] = [];
  private marked: HTMLElement | null = null;
  /** Folded parts, by their titles' path: kept when a build changes the outline. */
  private folded = new Set<string>();
  private place: Place;

  constructor(root: HTMLElement, place: Place) {
    this.place = place;
    this.el = document.createElement("nav");
    this.el.className = "phx-outline";
    this.el.setAttribute("aria-label", tr("outline.contents"));
    root.append(this.el);
    this.el.addEventListener("click", (ev) => {
      const t = ev.target as HTMLElement;
      const li = t.closest<HTMLElement>("li");
      if (!li) return;
      ev.preventDefault();
      if (t.closest(".phx-fold")) {
        const key = li.dataset.path!;
        if (li.classList.toggle("folded")) this.folded.add(key);
        else this.folded.delete(key);
        return;
      }
      const i = Number(li.dataset.i);
      const e = this.flat[i]?.e;
      if (e && e.p != null) this.place.goToPlace(e.p, e.y);
    });
  }

  get element(): HTMLElement {
    return this.el;
  }

  /** A build's outline. */
  set(items: Entry[]): void {
    this.flat = [];
    this.marked = null;
    if (!items.length) {
      this.el.replaceChildren(html`<p class="phx-none">${tr("outline.no_contents")}</p>`);
      return;
    }
    const list = (es: Entry[], path: string, depth: number): DocumentFragment =>
      html`<ul>${es.map((e) => {
        const i = this.flat.length;
        this.flat.push({ e, row: null as unknown as HTMLElement });
        const p = `${path}/${e.t}`;
        const kids = e.k.length ? list(e.k, p, depth + 1) : "";
        const cls = [e.k.length ? "parent" : "", this.folded.has(p) ? "folded" : ""].filter(Boolean).join(" ");
        return html`<li data-i="${i}" data-path="${p}" class="${cls}"><div class="phx-row" style="--d:${depth}">${e.k.length ? html`<span class="phx-fold" aria-hidden="true"></span>` : html`<span class="phx-dot"></span>`}<a href="#" class="phx-t" title="${e.t}">${e.t}</a>${e.p != null ? html`<span class="phx-p" title="${e.l != null && e.l !== String(Number(e.p) + 1) ? tr("outline.page_pdf_s_page", { label: e.l, page: Number(e.p) + 1 }) : tr("outline.page", { page: Number(e.p) + 1 })}">${e.l ?? Number(e.p) + 1}</span>` : ""}</div>${kids}</li>`;
      })}</ul>`;
    this.el.replaceChildren(list(items, "", 0));
    for (const li of this.el.querySelectorAll<HTMLElement>("li")) {
      const f = this.flat[Number(li.dataset.i)];
      if (f) f.row = li.querySelector(":scope > .phx-row")!;
    }
  }

  /** The page in view: the last item that starts on it or before is the one being read. */
  /**
   * The heading the reader is in: the last one at or above the view's top (page `page`, `top`
   * points down it; absent: the page's top). By the page alone, every heading on page 1 was
   * passed at once, and the last of them ("Results") marked while the Introduction was in view.
   */
  at(page: number, top = 0): void {
    let best: HTMLElement | null = null;
    for (const { e, row } of this.flat) {
      if (e.p == null) continue;
      if (e.p > page || (e.p === page && (e.y ?? 0) > top)) break;
      best = row;
    }
    // (above the first heading: the first one, the document's start)
    best ??= this.flat.find((f) => f.e.p != null)?.row ?? null;
    if (best === this.marked) return;
    this.marked?.classList.remove("here");
    best?.classList.add("here");
    this.marked = best;
    // (kept in sight, unless a fold hides it)
    if (best && best.offsetParent) {
      const r = best.getBoundingClientRect(), v = this.el.getBoundingClientRect();
      if (r.top < v.top || r.bottom > v.bottom) best.scrollIntoView({ block: "nearest" });
    }
  }
}

/** The sidebar's CSS, in the host's tokens where it has them (--ink, --dim, --bar). */
export const OUTLINE_CSS = `
.phx-outline { overflow: auto; font: inherit; color: var(--ph-fg, #333); padding: 6px 0 24px; text-align: start; }
/* (a heading is the document's words: its own direction, right to left or not, whatever the panel's) */
.phx-outline .phx-t { unicode-bidi: plaintext; }
.phx-outline ul { list-style: none; margin: 0; padding: 0; }
.phx-outline li.folded > ul { display: none; }
.phx-row { display: flex; align-items: baseline; gap: 6px; padding: 3px 10px 3px calc(10px + var(--d) * 14px); border-radius: var(--ph-radius, 4px); margin: 0 6px; }
.phx-row:hover { background: var(--ph-hover, rgb(127 127 127 / 12%)); }
.phx-row.here { box-shadow: inset 2px 0 var(--ph-accent, #3e63dd); background: var(--ph-hover, rgb(62 99 221 / 14%)); }
.phx-row.here .phx-t { font-weight: 600; }
.phx-t { flex: 1; min-width: 0; color: inherit; text-decoration: none; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; cursor: pointer; }
li.parent > .phx-row > .phx-t { font-weight: 500; }
.phx-p { color: var(--ph-fg2, #777); font-size: 12px; font-variant-numeric: tabular-nums; }
.phx-fold, .phx-dot { flex: none; width: 10px; text-align: center; color: var(--ph-fg2, #777); cursor: pointer; user-select: none; }
.phx-fold::before { content: "▾"; }
li.folded > .phx-row .phx-fold::before { content: "▸"; }
.phx-dot { cursor: default; }
.phx-none { color: var(--ph-fg2, #777); padding: 8px 16px; margin: 0; }
`;
