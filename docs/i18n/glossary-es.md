# PhiTeX’s interface in Spanish (Español): glossary

The words chosen for each idea, used everywhere in the drafts. Reviewers: please check these first; a change here is one change in every message that uses the word.

| Idea | English | Spanish | Note |
|---|---|---|---|
| Product names (never translated) | PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, pdfLaTeX, XeLaTeX, LuaLaTeX, latexdiff, VS Code, phitex watch | as English | Kept in Latin letters everywhere. “phitex watch”, “phitex session …” are commands. |
| build (noun/verb: PhiTeX making the PDF) | build, Built, Building… | generación, Generado, Generando… | PhiTeX builds by itself while you type; never “compile/recompile” for PhiTeX (Overleaf’s own button is “Recompile”). |
| Rebuild (button) | Rebuild | Regenerar |  |
| clean build / Clean rebuild | clean build, Clean rebuild | generación limpia, Regenerar desde cero | Rebuilding from scratch. The English rule: say “clean build”, never “cold build”. |
| typeset | Typesetting… | componer, Componiendo… | What TeX does to text. |
| preview | preview | vista previa |  |
| page / pages | page | página | Page numbers stay in Latin digits (1, 2, 3). |
| ± Changes (the button and its popover) | ± Changes | ± Cambios | Keep the ± sign. |
| Diff (a mode of Changes) | Diff | Diferencias | Marks what changed between two versions. |
| Blame (a mode of Changes) | Blame | Autoría | Colours each line by who wrote it. |
| Compare / Stop comparing | Compare, Stop comparing | Comparar, Dejar de comparar |  |
| problems / errors / warnings | Problems, error, warning | Problemas, error, advertencia |  |
| version (Overleaf history) / commit (git) | version, commit | versión, commit | Overleaf projects say “version”, git folders say “commit”: messages choose with {word, select, …}. |
| label (Overleaf) / tag (git) | label, tag | etiqueta, tag |  |
| working tree | Working tree | Árbol de trabajo | git’s uncommitted files. |
| notes / review / agent / proposal | note, review, agent, proposal | nota, revisión, agente, propuesta | An AI coding agent working on the document (phitex watch). |
| Settings / main file / engine | Settings, Main file, Engine | Ajustes, Archivo principal, Motor |  |
| packages / cache / format | packages, cache, format | paquetes, caché, formato | “format” is TeX’s precompiled format file. |
| Dark PDF / Colour lines / loading animation | Dark PDF, Colour lines, Loading animation | PDF oscuro, Líneas de color, Animación de carga |  |
| What’s new / tips / tour | What’s new, tips, tour | Novedades, consejos, recorrido |  |
| folders / status (Overleaf dashboard) | folders, status | carpetas, estado |  |
| debug info / report a problem | Copy debug info, Report a problem | Copiar información de depuración, Informar de un problema | The debug report itself stays English (it is for the developers). |
| Wasm engine / native engine | Wasm engine, native engine | motor Wasm, motor nativo | VS Code only. |
| Language setting | Language, Automatic | Idioma, Automático |  |

## For this language

- Plurals: `one` and `other` (`many` is only for millions; leave it out).
- Spanish runs long: the screenshots show where a word does not fit (an ellipsis …).
- Informal “tú”, as Overleaf’s own Spanish interface.

## How to review

1. Read this glossary first: one word per idea, used everywhere.
2. Open `review-es.csv` in a spreadsheet (LibreOffice, Excel, Google Sheets: UTF-8, comma separated). One row a message: its key, the English, the draft, where it appears (the area, then the file and line that show it, and what it is there: a tooltip, a button, a setting’s explanation), and the screenshot that shows it.
3. Write your correction in “your correction” (leave it empty if the draft is right) and anything else in “note”. Send the file back as it is: the key column is how each correction finds its place.

## What to keep as it is

- Anything in braces: `{name}`, `{n}`, `{file}` … are filled in by PhiTeX (a number, a file’s name). Move them where your language puts them, but do not translate or drop them.
- `{n, plural, one {…} other {…}}` and `{word, select, version {…} other {…}}`: the words in the inner braces are yours to translate; the keywords (`plural`, `select`, `one`, `other`, `version`, …) stay. `#` is the number.
- Tags `<b>…</b>`, `<code>…</code>`, `<kbd>…</kbd>`: keep them around the words they mark. What is inside `<code>` (a command, a file) stays as it is.
- Keys and shortcuts (Ctrl+F, Alt+Shift+P, Esc, `(m)`, `(t)`), TeX commands (`\label`, `\begin{document}`), file names, `` {`} `` and `{?}` (keys drawn as keycaps).
- A message that starts or ends with a space, “ · ” or “, ” is a piece added to another one: keep that space or punctuation.
- Product names: PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, the engines’ names.
