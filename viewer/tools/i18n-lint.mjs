// The interface's words are the string tables' (viewer/src/i18n): this
// finds an English literal left where a person reads it, in a source the
// tables cover. A literal is a person's when it is
//   - assigned to textContent, innerText, title, placeholder, ariaLabel;
//   - set as a title, aria-label, placeholder or alt attribute;
//   - such an attribute's value in an html`` template, or a template's text
//     between its tags;
//   - said by a host's or the panel's messages (msg, toast, confirm, alert,
//     VS Code's show…Message), or a button's words in h(…);
//   - a setting row's or a tip's words (label, help, title, text, detail,
//     button, header, body, description, tooltip, placeholder) in an object.
// Words are a literal with letters in it that is not a code: a name of a
// product, a key, a command, a TeX name (ALLOW_WORDS), or a literal the
// allowlist names for its file (the debug report, the AI prompt: English on
// purpose). A literal that holds a ${…} is checked by its static parts.
//
//   import { lint } from "./i18n-lint.mjs"; lint(files, allow) → [{ file, line, text, why }]
//   (allow: { "path/suffix" or "*": ["a literal", "a prefix*"] })

import fs from "node:fs";

/** Literals that are never translated: products, keys, codes, units, TeX. */
export const ALLOW_WORDS = [
  /^(PhiTeX|⚡ ?PhiTeX|⚡ ?Instant|Overleaf|Shelf|TeX Live|Instant|TeX Live \d{4}|pdfLaTeX|XeLaTeX|LuaLaTeX|LaTeX|TeX|PDF|PDF\.js|Wasm|WebAssembly|VS Code|GitHub|Email|Bad Apple!!|Windows 98|Mac OS 9|MS-DOS|Tetris|ACCL \| KAUST|Okabe–Ito|Noto Sans|latexdiff|git|minted|Pygments)$/,
  /^phitex( [a-z-]+)*( …)?$/, // a command
  /^(Ctrl|Shift|Alt|Cmd|⌘|Esc|Enter|Tab|Space|Home|End|PgUp|PgDn|Backspace|Delete)([+ ].*)?$/, // keys
  /^[\s\d.,:;·/×%+\-–—()…«»"'↑↓←→‹›▾▸✓✕⚡ⓘ±]*$/, // no words
  /^[\w.-]+\.(tex|pdf|toml|log|aux|bbl|bib|json|txt|cls|sty|gz)$/i, // a file
  /^\\[A-Za-z@]+/, // a TeX command
  /^(\d+(\.\d+)?\s?(ms|s|min|kB|KB|MB|GB|GiB|px|%))$/, // a quantity
  /^v\d/,
];

const VISIBLE_PROPS = "textContent|innerText|title|placeholder|ariaLabel";
const ATTRS = "title|aria-label|placeholder|alt";
const CALLS = "msg|toast|confirm|alert|showInformationMessage|showWarningMessage|showErrorMessage";
const KEYS = "label|help|title|text|detail|button|header|body|description|tooltip|placeholder|placeHolder|disabled|badgeTitle|byline";

/** `s` has words a person reads: letters, and not one of ALLOW_WORDS. */
export function words(s) {
  let t = s;
  for (let k = t.indexOf("${"); k >= 0; k = t.indexOf("${")) t = `${t.slice(0, k)} ${t.slice(skipExpr(t, k + 2))}`;
  t = t.replace(/&nbsp;|&[a-z]+;/g, " ").replace(/\$\([\w~-]+\)/g, " ").trim();
  // (markup, a style sheet: code)
  if (/^<[a-zA-Z!]/.test(t)) return false;
  if (/[{};]/.test(t) && /:\s*[^ ]/.test(t) && /;/.test(t)) return false;
  if (!/[A-Za-z]{2,}/.test(t)) return false;
  // (one lowercase name: an icon's, a kind's, a class's, never a sentence)
  if (/^[a-z][a-z0-9_-]*$/.test(t)) return false;
  return !ALLOW_WORDS.some((re) => re.test(t));
}

/** The source with its comments blanked (their lines kept), strings and templates as they are. */
function uncomment(src) {
  let out = "", i = 0;
  const n = src.length;
  // (a stack of what we are in: "`" a template, "{" a ${…} inside one)
  const stack = [];
  while (i < n) {
    const c = src[i], d = src[i + 1];
    const inTpl = stack.at(-1) === "`";
    if (inTpl) {
      if (c === "\\") (out += c + d), (i += 2);
      else if (c === "`") stack.pop(), (out += c), i++;
      else if (c === "$" && d === "{") stack.push("{"), (out += "${"), (i += 2);
      else (out += c), i++;
      continue;
    }
    if (c === "/" && d === "/") {
      while (i < n && src[i] !== "\n") (out += " "), i++;
      continue;
    }
    if (c === "/" && d === "*") {
      while (i < n && !(src[i] === "*" && src[i + 1] === "/")) (out += src[i] === "\n" ? "\n" : " "), i++;
      (out += "  "), (i += 2);
      continue;
    }
    if (c === '"' || c === "'") {
      const q = c;
      out += c;
      i++;
      while (i < n && src[i] !== q && src[i] !== "\n") {
        if (src[i] === "\\") (out += src[i] + src[i + 1]), (i += 2);
        else (out += src[i]), i++;
      }
      out += src[i] ?? "";
      i++;
      continue;
    }
    if (c === "`") stack.push("`"), (out += c), i++;
    else if (c === "{" && stack.length) stack.push("{"), (out += c), i++;
    else if (c === "}" && stack.at(-1) === "{") stack.pop(), (out += c), i++;
    else (out += c), i++;
  }
  return out;
}

/** Past the template whose text starts at `i` (after its backtick). */
function skipTemplate(src, i) {
  while (i < src.length) {
    if (src[i] === "\\") i += 2;
    else if (src[i] === "`") return i + 1;
    else if (src[i] === "$" && src[i + 1] === "{") i = skipExpr(src, i + 2);
    else i++;
  }
  return i;
}

/** Past the ${…} whose expression starts at `i`. */
function skipExpr(src, i) {
  let depth = 1;
  while (i < src.length) {
    const c = src[i];
    if (c === "`") i = skipTemplate(src, i + 1);
    else if (c === '"' || c === "'") {
      i++;
      while (i < src.length && src[i] !== c) i += src[i] === "\\" ? 2 : 1;
      i++;
    } else if (c === "{") depth++, i++;
    else if (c === "}") {
      if (!--depth) return i + 1;
      i++;
    } else i++;
  }
  return i;
}

/** Each html`…` / svg`…` template's markup (its static parts, a value's place \u0000), with where it starts; the templates inside its values too. */
function templates(src) {
  const out = [];
  for (const m of src.matchAll(/\b(html|svg)`/g)) {
    let i = m.index + m[0].length, markup = "";
    while (i < src.length && src[i] !== "`") {
      if (src[i] === "\\") (markup += src[i] + src[i + 1]), (i += 2);
      else if (src[i] === "$" && src[i + 1] === "{") (markup += "\u0000"), (i = skipExpr(src, i + 2));
      else (markup += src[i]), i++;
    }
    out.push([m.index, markup]);
  }
  return out;
}

/** The literals of `files` a person reads in English (not in `allow`: { "path/suffix": ["literal", …] }). */
export function lint(files, allow = {}) {
  const found = [];
  for (const file of files) {
    const raw = fs.readFileSync(file, "utf8");
    const src = uncomment(raw);
    const lineAt = (at) => src.slice(0, at).split("\n").length;
    const allowed = Object.entries(allow).flatMap(([suffix, list]) => (suffix === "*" || file.endsWith(suffix) ? list : []));
    const add = (at, text, why) => {
      const t = text.replace(/\s+/g, " ").trim();
      if (!words(t) || allowed.some((a) => t === a || (a.endsWith("*") && t.startsWith(a.slice(0, -1))))) return;
      found.push({ file, line: lineAt(at), text: t, why });
    };
    const lit = String.raw`("([^"\\\n]|\\.)*"|'([^'\\\n]|\\.)*'|` + "`[^`]*`)";
    const unq = (s) => s.slice(1, -1);
    for (const m of src.matchAll(new RegExp(String.raw`\.(${VISIBLE_PROPS})\s*=\s*${lit}`, "g"))) add(m.index, unq(m[2]), m[1]);
    for (const m of src.matchAll(new RegExp(String.raw`setAttribute\(\s*"(${ATTRS})"\s*,\s*${lit}`, "g"))) add(m.index, unq(m[2]), m[1]);
    for (const m of src.matchAll(new RegExp(String.raw`\b(${CALLS})\(\s*${lit}`, "g"))) add(m.index, unq(m[2]), `${m[1]}()`);
    for (const m of src.matchAll(new RegExp(String.raw`[{,]\s*"?(${KEYS})"?\s*:\s*${lit}`, "g"))) add(m.index, unq(m[2]), m[1]);
    // (h("button", {…}, "words"): a string child of an element made with h)
    for (const m of src.matchAll(new RegExp(String.raw`\bh\(\s*"[a-z0-9]+"\s*,\s*(\{[^{}]*\}|null|undefined)\s*,((\s*${lit}\s*,?)+)`, "g")))
      for (const s of m[2].matchAll(new RegExp(lit, "g"))) add(m.index, unq(s[0]), "h()");
    // (markup given as a string: innerHTML, insertAdjacentHTML; checked as a template's)
    const strings = [...src.matchAll(new RegExp(String.raw`(\.innerHTML\s*=|insertAdjacentHTML\(\s*"[a-z]+"\s*,)\s*((\s*\+?\s*${lit})+)`, "g"))].map((m) => [m.index, [...m[2].matchAll(new RegExp(lit, "g"))].map((x) => unq(x[0])).join("")]);
    for (const [at, markup] of [...templates(src), ...strings]) {
      for (const m of markup.matchAll(new RegExp(String.raw`\s(${ATTRS})="([^"\u0000]*)"`, "g"))) add(at + m.index, m[2], `${m[1]}=`);
      const text = markup.replace(/<[^>]*>/g, (t) => "\u0001".repeat(t.length));
      for (const m of text.matchAll(/[^\u0000\u0001]+/g)) add(at + m.index, m[0], "text");
    }
  }
  return found;
}
