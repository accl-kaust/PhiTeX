# PhiTeX’s interface in Arabic (العربية): glossary

The words chosen for each idea, used everywhere in the drafts. Reviewers: please check these first; a change here is one change in every message that uses the word.

| Idea | English | Arabic | Note |
|---|---|---|---|
| Product names (never translated) | PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, pdfLaTeX, XeLaTeX, LuaLaTeX, latexdiff, VS Code, phitex watch | as English | Kept in Latin letters everywhere. “phitex watch”, “phitex session …” are commands. |
| build (noun/verb: PhiTeX making the PDF) | build, Built, Building… | بناء، تم البناء، جارٍ البناء… | PhiTeX builds by itself while you type; never “compile/recompile” for PhiTeX (Overleaf’s own button is “Recompile”). |
| Rebuild (button) | Rebuild | إعادة البناء |  |
| clean build / Clean rebuild | clean build, Clean rebuild | بناء نظيف، إعادة بناء نظيفة | Rebuilding from scratch. The English rule: say “clean build”, never “cold build”. |
| typeset | Typesetting… | تنضيد | What TeX does to text. |
| preview | preview | معاينة |  |
| page / pages | page | صفحة | Page numbers stay in Latin digits (1, 2, 3). |
| ± Changes (the button and its popover) | ± Changes | ± التغييرات | Keep the ± sign. |
| Diff (a mode of Changes) | Diff | الفروق | Marks what changed between two versions. |
| Blame (a mode of Changes) | Blame | التأليف | Colours each line by who wrote it. |
| Compare / Stop comparing | Compare, Stop comparing | المقارنة، إيقاف المقارنة |  |
| problems / errors / warnings | Problems, error, warning | المشكلات، خطأ، تحذير |  |
| version (Overleaf history) / commit (git) | version, commit | نسخة، إيداع | Overleaf projects say “version”, git folders say “commit”: messages choose with {word, select, …}. |
| label (Overleaf) / tag (git) | label, tag | تسمية، وسم |  |
| working tree | Working tree | شجرة العمل | git’s uncommitted files. |
| notes / review / agent / proposal | note, review, agent, proposal | ملاحظة، مراجعة، وكيل، اقتراح | An AI coding agent working on the document (phitex watch). |
| Settings / main file / engine | Settings, Main file, Engine | الإعدادات، الملف الرئيسي، المحرك |  |
| packages / cache / format | packages, cache, format | حزم، الذاكرة المؤقتة، الصيغة | “format” is TeX’s precompiled format file. |
| Dark PDF / Colour lines / loading animation | Dark PDF, Colour lines, Loading animation | PDF داكن، أسطر ملوّنة، رسم متحرك للتحميل |  |
| What’s new / tips / tour | What’s new, tips, tour | ما الجديد، نصائح، جولة |  |
| folders / status (Overleaf dashboard) | folders, status | مجلدات، حالة |  |
| debug info / report a problem | Copy debug info, Report a problem | نسخ معلومات التصحيح، الإبلاغ عن مشكلة | The debug report itself stays English (it is for the developers). |
| Wasm engine / native engine | Wasm engine, native engine | محرك Wasm، المحرك الأصلي | VS Code only. |
| Language setting | Language, Automatic | اللغة، تلقائي |  |

## For this language

- Right to left: PhiTeX’s panels, menus and dialogs turn round; the PDF’s pages never do. Arrows that point along a path are written ← (Settings ← Build ← Engine).
- Plurals use all six of Arabic’s forms: `{n, plural, zero {…} one {…} two {…} few {# …} many {# …} other {# …}}`. `zero` may be left out (then `other` is used).
- Digits are Latin (0–9), as page numbers and the PDF write them. Say so if you prefer Arabic-Indic digits (٠–٩): it is one switch.
- A key combination at the start of a sentence (Ctrl+click) is written “النقر مع Ctrl” so that right-to-left text does not jumble it.

## How to review

1. Read this glossary first: one word per idea, used everywhere.
2. Open `review-ar.csv` in a spreadsheet (LibreOffice, Excel, Google Sheets: UTF-8, comma separated). One row a message: its key, the English, the draft, where it appears (the area, then the file and line that show it, and what it is there: a tooltip, a button, a setting’s explanation), and the screenshot that shows it.
3. Write your correction in “your correction” (leave it empty if the draft is right) and anything else in “note”. Send the file back as it is: the key column is how each correction finds its place.

## What to keep as it is

- Anything in braces: `{name}`, `{n}`, `{file}` … are filled in by PhiTeX (a number, a file’s name). Move them where your language puts them, but do not translate or drop them.
- `{n, plural, one {…} other {…}}` and `{word, select, version {…} other {…}}`: the words in the inner braces are yours to translate; the keywords (`plural`, `select`, `one`, `other`, `version`, …) stay. `#` is the number.
- Tags `<b>…</b>`, `<code>…</code>`, `<kbd>…</kbd>`: keep them around the words they mark. What is inside `<code>` (a command, a file) stays as it is.
- Keys and shortcuts (Ctrl+F, Alt+Shift+P, Esc, `(m)`, `(t)`), TeX commands (`\label`, `\begin{document}`), file names, `` {`} `` and `{?}` (keys drawn as keycaps).
- A message that starts or ends with a space, “ · ” or “, ” is a piece added to another one: keep that space or punctuation.
- Product names: PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, the engines’ names.
