# PhiTeX’s interface in Hindi (हिन्दी): glossary

The words chosen for each idea, used everywhere in the drafts. Reviewers: please check these first; a change here is one change in every message that uses the word.

| Idea | English | Hindi | Note |
|---|---|---|---|
| Product names (never translated) | PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, pdfLaTeX, XeLaTeX, LuaLaTeX, latexdiff, VS Code, phitex watch | as English | Kept in Latin letters everywhere. “phitex watch”, “phitex session …” are commands. |
| build (noun/verb: PhiTeX making the PDF) | build, Built, Building… | बिल्ड, बिल्ड हो गया, बिल्ड हो रहा है… | PhiTeX builds by itself while you type; never “compile/recompile” for PhiTeX (Overleaf’s own button is “Recompile”). |
| Rebuild (button) | Rebuild | फिर से बिल्ड करें |  |
| clean build / Clean rebuild | clean build, Clean rebuild | क्लीन बिल्ड, क्लीन रीबिल्ड | Rebuilding from scratch. The English rule: say “clean build”, never “cold build”. |
| typeset | Typesetting… | टाइपसेट | What TeX does to text. |
| preview | preview | प्रीव्यू |  |
| page / pages | page | पेज | Page numbers stay in Latin digits (1, 2, 3). |
| ± Changes (the button and its popover) | ± Changes | ± बदलाव | Keep the ± sign. |
| Diff (a mode of Changes) | Diff | अंतर | Marks what changed between two versions. |
| Blame (a mode of Changes) | Blame | लेखक | Colours each line by who wrote it. |
| Compare / Stop comparing | Compare, Stop comparing | तुलना, तुलना बंद करें |  |
| problems / errors / warnings | Problems, error, warning | समस्याएँ, त्रुटि, चेतावनी |  |
| version (Overleaf history) / commit (git) | version, commit | संस्करण, कमिट | Overleaf projects say “version”, git folders say “commit”: messages choose with {word, select, …}. |
| label (Overleaf) / tag (git) | label, tag | लेबल, टैग |  |
| working tree | Working tree | वर्किंग ट्री | git’s uncommitted files. |
| notes / review / agent / proposal | note, review, agent, proposal | नोट, समीक्षा, एजेंट, प्रस्ताव | An AI coding agent working on the document (phitex watch). |
| Settings / main file / engine | Settings, Main file, Engine | सेटिंग्स, मुख्य फ़ाइल, इंजन |  |
| packages / cache / format | packages, cache, format | पैकेज, कैश, फ़ॉर्मेट | “format” is TeX’s precompiled format file. |
| Dark PDF / Colour lines / loading animation | Dark PDF, Colour lines, Loading animation | डार्क PDF, रंगीन पंक्तियाँ, लोडिंग एनिमेशन |  |
| What’s new / tips / tour | What’s new, tips, tour | नया क्या है, सुझाव, टूर |  |
| folders / status (Overleaf dashboard) | folders, status | फ़ोल्डर, स्थिति |  |
| debug info / report a problem | Copy debug info, Report a problem | डिबग जानकारी कॉपी करें, समस्या की रिपोर्ट करें | The debug report itself stays English (it is for the developers). |
| Wasm engine / native engine | Wasm engine, native engine | Wasm इंजन, नेटिव इंजन | VS Code only. |
| Language setting | Language, Automatic | भाषा, स्वचालित |  |

## For this language

- Plurals: `one` and `other`.
- Technical words are mostly the English ones in Devanagari (बिल्ड, प्रीव्यू, कैश), as Hindi software usually writes them; say so where a Hindi word reads better.

## How to review

1. Read this glossary first: one word per idea, used everywhere.
2. Open `review-hi.csv` in a spreadsheet (LibreOffice, Excel, Google Sheets: UTF-8, comma separated). One row a message: its key, the English, the draft, where it appears (the area, then the file and line that show it, and what it is there: a tooltip, a button, a setting’s explanation), and the screenshot that shows it.
3. Write your correction in “your correction” (leave it empty if the draft is right) and anything else in “note”. Send the file back as it is: the key column is how each correction finds its place.

## What to keep as it is

- Anything in braces: `{name}`, `{n}`, `{file}` … are filled in by PhiTeX (a number, a file’s name). Move them where your language puts them, but do not translate or drop them.
- `{n, plural, one {…} other {…}}` and `{word, select, version {…} other {…}}`: the words in the inner braces are yours to translate; the keywords (`plural`, `select`, `one`, `other`, `version`, …) stay. `#` is the number.
- Tags `<b>…</b>`, `<code>…</code>`, `<kbd>…</kbd>`: keep them around the words they mark. What is inside `<code>` (a command, a file) stays as it is.
- Keys and shortcuts (Ctrl+F, Alt+Shift+P, Esc, `(m)`, `(t)`), TeX commands (`\label`, `\begin{document}`), file names, `` {`} `` and `{?}` (keys drawn as keycaps).
- A message that starts or ends with a space, “ · ” or “, ” is a piece added to another one: keep that space or punctuation.
- Product names: PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, the engines’ names.
