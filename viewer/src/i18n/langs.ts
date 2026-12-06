// The interface's languages and how one is chosen from a host's and a
// browser's language tags, without the tables (index.ts re-exports these;
// a host's small boot script, the extension's popup and dashboard, takes
// them from here without loading every language's words).

/** The interface's languages, English first (the source and the fallback). */
export const LANGS = ["en", "ar", "zh-CN", "hi", "es"] as const;
export type Lang = (typeof LANGS)[number];
/** Each language's own name (the Language setting's choices). */
export const LANG_NAMES: Record<Lang, string> = { en: "English", ar: "العربية", "zh-CN": "中文", hi: "हिन्दी", es: "Español" };
/** The setting's value for "Automatic": the host's language. */
export const AUTO = "auto";

/** The first of `tags` (BCP 47: "es-MX", "zh-Hans-CN", "ar") that is one of LANGS; else English. Chinese is Simplified's unless it says Traditional (zh-TW, zh-HK, zh-Hant: English). */
export function pick(tags: readonly (string | null | undefined)[]): Lang {
  return found(tags) ?? "en";
}

function found(tags: readonly (string | null | undefined)[]): Lang | null {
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
  return null;
}

/**
 * "Automatic": the host's interface language (Overleaf's) when it is one of
 * ours other than English, else the browser's `browser` languages, else
 * English. Overleaf has no Arabic or Hindi interface, so its English (or a
 * language we have no table for) says nothing of the person's: their
 * browser's languages do.
 */
export function autoLang(host: string | null | undefined, browser: readonly (string | null | undefined)[] = []): Lang {
  const h = found([host]);
  return h && h !== "en" ? h : pick(browser);
}

/** The language for the setting `pref` ("auto", unset, or a language): that language, else autoLang(host, browser). */
export function chooseLang(pref: unknown, host: string | null | undefined, browser: readonly (string | null | undefined)[] = []): Lang {
  return typeof pref === "string" && pref && pref !== AUTO ? pick([pref]) : autoLang(host, browser);
}
