// "Did you know" while a first build runs (panel.ts, under the opening's
// step): PhiTeX's features and a little LaTeX, each checked true. A hint
// may name the hosts it holds in (a key only the watch's page has). The
// user's list will grow; keep each one short, true and checked. A key
// is written {KEY} and drawn as a key cap ([`keyed`]): after "Did you
// know?" a bare ? (or `) read as punctuation.

import { tr } from "./i18n/index.ts";

export interface Hint {
  text: string;
  /** The hosts it is true in (none: every one). */
  hosts?: ("overleaf" | "vscode" | "watch")[];
}

export const HINTS: Hint[] = [
  { text: tr("hints.double_click_word_on") },
  { text: tr("hints.phitex_builds_automatically_as") },
  { text: tr("hints.press_see_everything_phitex"), hosts: ["watch"] },
  { text: tr("hints.press_over_pages_for"), hosts: ["watch"] },
  { text: tr("hints.changes_marks_what_changed"), hosts: ["watch", "vscode"] },
  { text: tr("hints.put_label_after_caption") },
  { text: tr("hints.space_where_line_never") },
  { text: tr("hints.you_can_pick_your") },
  { text: tr("hints.donald_knuth_began_tex") },
];

/** The hints true in `host`. */
export function hintsFor(host: "overleaf" | "vscode" | "watch"): string[] {
  return HINTS.filter((h) => !h.hosts || h.hosts.includes(host)).map((h) => h.text);
}

/** `text` with its keys ({KEY}) as plain text, in brackets: where a
 * hint is typed or drawn letter by letter. */
export function plain(text: string): string {
  return text.replace(/\{([^{}]+)\}/g, "[$1]");
}

/** `el` holding `text` (after `before`), each key ({KEY}) a key cap: a
 * `<kbd>` drawn as a small raised button in the text's own font size. */
export function keyed(el: Element, text: string, before = ""): void {
  if (!document.getElementById("phx-keycap")) {
    const st = document.createElement("style");
    st.id = "phx-keycap";
    st.textContent = `kbd.phx-key { display: inline-block; min-width: 1.1em; padding: 0 .35em; margin: 0 .1em;
      font: inherit; font-style: normal; font-weight: 600; line-height: 1.35; text-align: center;
      border: 1px solid currentColor; border-bottom-width: 2px; border-radius: .3em; opacity: .9; }`;
    document.head.append(st);
  }
  const parts = text.split(/\{([^{}]+)\}/);
  el.replaceChildren(
    before,
    ...parts.map((t, k) => (k % 2 ? Object.assign(document.createElement("kbd"), { className: "phx-key", textContent: t }) : t)),
  );
}
