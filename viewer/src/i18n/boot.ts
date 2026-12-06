// The watch's language (crates/cli/viewer/cli.ts and dir.ts import this
// first, before any module makes its words): `language` in the user's
// phitex.toml, as the watch puts it in the page (`#phitex-prefs`,
// crates/cli/src/view.rs), else the browser's languages. The page is ours,
// so it takes the language's direction; the pages of the PDF are never
// mirrored (their stage is left to right: print.ts).

import { dir, lang, setLang } from "./index.ts";

let pref: unknown = null;
try {
  pref = (JSON.parse(document.getElementById("phitex-prefs")?.textContent ?? "null") as { language?: unknown } | null)?.language;
} catch {
  // (no preferences in the page: the browser's languages)
}
setLang(typeof pref === "string" ? pref : null, navigator.languages?.length ? navigator.languages : [navigator.language]);
document.documentElement.lang = lang();
document.documentElement.dir = dir();
