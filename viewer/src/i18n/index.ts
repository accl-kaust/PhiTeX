// The interface's words in the person's language: one table per language
// (en.ts, the source; ar.ts, es.ts, hi.ts, zh-CN.ts, each a translation of
// every key of en.ts), shared by the viewer and the extensions (the
// frontends take them through the PhiTeX they pin). tr(key, params) is a
// key's message with its placeholders filled: `{name}`, and ICU's plural
// and select (`{n, plural, one {# file} other {# files}}`: Arabic's six
// forms, as Intl.PluralRules names them; `#` the number in the language's
// digits). A `{word}` that names no parameter is text (TeX's
// `\begin{document}` stays as written), as is `{ word }` with spaces.
//
// The language is chosen once, before the interface is made (a host calls
// setLang first: the watch from the browser's languages, Overleaf from its
// own interface language, VS Code from its display language; the
// "Language" setting overrides each); a change takes effect at the next
// load. Anything not one of LANGS is English. Tests run in English.

import { en } from "./en.ts";
import { ar } from "./ar.ts";
import { es } from "./es.ts";
import { hi } from "./hi.ts";
import { zhCN } from "./zh-CN.ts";

export type Key = keyof typeof en;
export type Messages = Record<Key, string>;
export type Params = Record<string, string | number>;

export { AUTO, LANGS, LANG_NAMES, autoLang, chooseLang, pick, type Lang } from "./langs.ts";
import { AUTO, LANGS, autoLang, pick, type Lang } from "./langs.ts";

const TABLES: Record<Lang, Messages> = { en, ar, "zh-CN": zhCN, hi, es };
/**
 * Arabic's digits: "latn" (0123, as page numbers and the PDF write them) or
 * "arab" (٠١٢٣). The one switch for all of Arabic's numbers (Intl's numbers,
 * plurals' `#`, dates).
 */
export const ARABIC_DIGITS: "latn" | "arab" = "latn";
/** Each language's locale for Intl. */
const LOCALES: Record<Lang, string> = { en: "en", ar: `ar-u-nu-${ARABIC_DIGITS}`, "zh-CN": "zh-CN", hi: "hi", es: "es" };

// (a host sets __PHITEX_LANG__ before this loads: a language, or "auto" with
// __PHITEX_LANG_HOST__ its own interface language, Overleaf's, the browser's
// languages after it: autoLang. Unset (tests, a host that calls setLang): English)
const boot = globalThis as { __PHITEX_LANG__?: string; __PHITEX_LANG_HOST__?: string; navigator?: { languages?: readonly string[] } };
let current: Lang = boot.__PHITEX_LANG__ !== AUTO ? pick([boot.__PHITEX_LANG__]) : autoLang(boot.__PHITEX_LANG_HOST__, boot.navigator?.languages ?? []);

/** Choose the language: `pref` (a Language setting: one of LANGS, or "auto"/empty) over `auto` (the host's languages, best first). */
export function setLang(pref: string | null | undefined, auto: readonly (string | null | undefined)[] = []): Lang {
  current = pref && pref !== AUTO ? pick([pref]) : pick(auto);
  return current;
}

/** The language chosen. */
export function lang(): Lang {
  return current;
}

/** Its locale for Intl (numbers, dates, plural rules). */
export function locale(l: Lang = current): string {
  return LOCALES[l];
}

/** Its writing direction: Arabic's right to left. */
export function dir(l: Lang = current): "rtl" | "ltr" {
  return l === "ar" ? "rtl" : "ltr";
}

/** `s` (a number with its unit, a file's name, code) kept left to right inside right-to-left words (an isolate, U+2066…U+2069); as it is in a left-to-right language. */
export function ltr(s: string): string {
  return current === "ar" && s ? `\u2066${s}\u2069` : s;
}

/** `el` marked with the language and its direction (a root of ours: a panel, a menu, a dialog, a popover). */
export function localize<E extends Element>(el: E): E {
  el.setAttribute("lang", current);
  el.setAttribute("dir", dir());
  return el;
}

/** `n` in the language's digits and separators (no grouping below 10 000: page numbers stay "1234"). */
export function num(n: number, opts: Intl.NumberFormatOptions = {}): string {
  return new Intl.NumberFormat(LOCALES[current], { maximumFractionDigits: 3, useGrouping: "min2", ...opts } as unknown as Intl.NumberFormatOptions).format(n);
}

/** The message of `key` in the language chosen, its placeholders filled from `params`. */
export function tr(key: Key, params?: Params): string {
  const msg = TABLES[current][key] ?? en[key] ?? key;
  return params || msg.includes("{") ? format(msg, params ?? {}, current) : msg;
}

/** As tr, in language `l` (a test's, a check's). */
export function trIn(l: Lang, key: Key, params?: Params): string {
  return format(TABLES[l][key] ?? en[key], params ?? {}, l);
}

/** The table of language `l` (the checks). */
export function table(l: Lang): Messages {
  return TABLES[l];
}

/** `msg` (an ICU message: `{name}`, `{n, plural, …}`, `{x, select, …}`) with `params` in it, in `l`'s plural rules and digits. */
export function format(msg: string, params: Params, l: Lang, hash?: string): string {
  let out = "";
  let i = 0;
  while (i < msg.length) {
    const c = msg[i];
    if (c === "#" && hash !== undefined) {
      out += hash;
      i++;
      continue;
    }
    if (c !== "{") {
      out += c;
      i++;
      continue;
    }
    const m = /^\{([A-Za-z_]\w*)(\}|,\s*(plural|select)\s*,)/.exec(msg.slice(i));
    if (!m || !(m[1] in params)) {
      out += c;
      i++;
      continue;
    }
    const v = params[m[1]];
    if (m[2] === "}") {
      out += typeof v === "number" ? numIn(l, v) : v;
      i += m[0].length;
      continue;
    }
    // (the options: `selector {message}` until the closing brace)
    let j = i + m[0].length;
    const opts: Record<string, string> = {};
    for (;;) {
      while (j < msg.length && /\s/.test(msg[j])) j++;
      if (j >= msg.length || msg[j] === "}") {
        j++;
        break;
      }
      const sel = /^(=\d+|[\w-]+)\s*\{/.exec(msg.slice(j));
      if (!sel) break;
      j += sel[0].length;
      let depth = 1;
      const from = j;
      while (j < msg.length && depth) {
        if (msg[j] === "{") depth++;
        else if (msg[j] === "}") depth--;
        j++;
      }
      opts[sel[1]] = msg.slice(from, j - 1);
    }
    if (m[3] === "plural") {
      const n = Number(v);
      const sub = opts[`=${n}`] ?? opts[new Intl.PluralRules(LOCALES[l]).select(n)] ?? opts.other ?? "";
      out += format(sub, params, l, numIn(l, n));
    } else out += format(opts[String(v)] ?? opts.other ?? "", params, l, hash);
    i = j;
  }
  return out;
}

function numIn(l: Lang, n: number): string {
  return new Intl.NumberFormat(LOCALES[l], { maximumFractionDigits: 3, useGrouping: "min2" } as unknown as Intl.NumberFormatOptions).format(n);
}
