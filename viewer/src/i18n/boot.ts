// The watch's language (crates/cli/viewer/cli.ts and dir.ts import this
// first, before any module makes its words): the Language setting kept in
// this page's storage, else the browser's languages. The page is ours, so
// it takes the language's direction; the pages of the PDF are never
// mirrored (their stage is left to right: print.ts).

import { LANG_KEY, dir, lang, setLang } from "./index.ts";

let pref: string | null = null;
try {
  pref = localStorage.getItem(LANG_KEY);
} catch {
  // (storage refused: the browser's languages)
}
setLang(pref, navigator.languages?.length ? navigator.languages : [navigator.language]);
document.documentElement.lang = lang();
document.documentElement.dir = dir();
