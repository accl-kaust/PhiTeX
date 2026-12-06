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

/** The interface's languages, English first (the source and the fallback). */
export const LANGS = ["en", "ar", "zh-CN", "hi", "es"] as const;
export type Lang = (typeof LANGS)[number];
/** Each language's own name (the Language setting's choices). */
export const LANG_NAMES: Record<Lang, string> = { en: "English", ar: "العربية", "zh-CN": "中文", hi: "हिन्दी", es: "Español" };
/** The setting's value for "Automatic": the host's language. */
export const AUTO = "auto";
/** Where a person's choice is kept in a page's storage (the watch; the extensions keep theirs in their settings). */
export const LANG_KEY = "phitex.lang";

const TABLES: Record<Lang, Messages> = { en, ar, "zh-CN": zhCN, hi, es };
/** Each language's locale for Intl: Arabic with Latin digits (as page numbers and the PDF write them). */
const LOCALES: Record<Lang, string> = { en: "en", ar: "ar-u-nu-latn", "zh-CN": "zh-CN", hi: "hi", es: "es" };

let current: Lang = pick([(globalThis as { __PHITEX_LANG__?: string }).__PHITEX_LANG__ ?? "en"]);

/** The first of `tags` (BCP 47: "es-MX", "zh-Hans-CN", "ar") that is one of LANGS; else English. Chinese is Simplified's unless it says Traditional (zh-TW, zh-HK, zh-Hant: English). */
export function pick(tags: readonly (string | null | undefined)[]): Lang {
  for (const raw of tags) {
    if (!raw) continue;
    const tag = raw.trim().replace(/_/g, "-").toLowerCase();
    const base = tag.split("-")[0];
    if (base === "zh") {
      if (/-(hant|tw|hk|mo)\b/.test(tag)) continue;
      return "zh-CN";
    }
    const hit = LANGS.find((l) => l.toLowerCase() === base);
    if (hit) return hit;
  }
  return "en";
}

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
