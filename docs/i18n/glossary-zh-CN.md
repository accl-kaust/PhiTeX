# PhiTeX’s interface in Chinese, Simplified (中文): glossary

The words chosen for each idea, used everywhere in the drafts. Reviewers: please check these first; a change here is one change in every message that uses the word.

| Idea | English | Chinese, Simplified | Note |
|---|---|---|---|
| Product names (never translated) | PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, pdfLaTeX, XeLaTeX, LuaLaTeX, latexdiff, VS Code, phitex watch | as English | Kept in Latin letters everywhere. “phitex watch”, “phitex session …” are commands. |
| build (noun/verb: PhiTeX making the PDF) | build, Built, Building… | 构建、已构建、正在构建… | PhiTeX builds by itself while you type; never “compile/recompile” for PhiTeX (Overleaf’s own button is “Recompile”). |
| Rebuild (button) | Rebuild | 重新构建 |  |
| clean build / Clean rebuild | clean build, Clean rebuild | 完整构建、完整重建 | Rebuilding from scratch. The English rule: say “clean build”, never “cold build”. |
| typeset | Typesetting… | 排版 | What TeX does to text. |
| preview | preview | 预览 |  |
| page / pages | page | 页 | Page numbers stay in Latin digits (1, 2, 3). |
| ± Changes (the button and its popover) | ± Changes | ± 更改 | Keep the ± sign. |
| Diff (a mode of Changes) | Diff | 差异 | Marks what changed between two versions. |
| Blame (a mode of Changes) | Blame | 溯源 | Colours each line by who wrote it. |
| Compare / Stop comparing | Compare, Stop comparing | 比较、停止比较 |  |
| problems / errors / warnings | Problems, error, warning | 问题、错误、警告 |  |
| version (Overleaf history) / commit (git) | version, commit | 版本、提交 | Overleaf projects say “version”, git folders say “commit”: messages choose with {word, select, …}. |
| label (Overleaf) / tag (git) | label, tag | 标签、标签 |  |
| working tree | Working tree | 工作区 | git’s uncommitted files. |
| notes / review / agent / proposal | note, review, agent, proposal | 批注、审阅、智能体、提案 | An AI coding agent working on the document (phitex watch). |
| Settings / main file / engine | Settings, Main file, Engine | 设置、主文件、引擎 |  |
| packages / cache / format | packages, cache, format | 宏包、缓存、格式文件 | “format” is TeX’s precompiled format file. |
| Dark PDF / Colour lines / loading animation | Dark PDF, Colour lines, Loading animation | 深色 PDF、彩色行、加载动画 |  |
| What’s new / tips / tour | What’s new, tips, tour | 新功能、提示、导览 |  |
| folders / status (Overleaf dashboard) | folders, status | 文件夹、状态 |  |
| debug info / report a problem | Copy debug info, Report a problem | 复制调试信息、报告问题 | The debug report itself stays English (it is for the developers). |
| Wasm engine / native engine | Wasm engine, native engine | Wasm 引擎、本机引擎 | VS Code only. |
| Language setting | Language, Automatic | 语言、自动 |  |

## For this language

- No plural forms: `{n, plural, other {# 个…}}`.
- Full-width punctuation (，。：（）) around Chinese text; product names and code keep Latin spacing.

## How to review

1. Read this glossary first: one word per idea, used everywhere.
2. Open `review-zh-CN.csv` in a spreadsheet (LibreOffice, Excel, Google Sheets: UTF-8, comma separated). One row a message: its key, the English, the draft, where it appears (the area, then the file and line that show it, and what it is there: a tooltip, a button, a setting’s explanation), and the screenshot that shows it.
3. Write your correction in “your correction” (leave it empty if the draft is right) and anything else in “note”. Send the file back as it is: the key column is how each correction finds its place.

## What to keep as it is

- Anything in braces: `{name}`, `{n}`, `{file}` … are filled in by PhiTeX (a number, a file’s name). Move them where your language puts them, but do not translate or drop them.
- `{n, plural, one {…} other {…}}` and `{word, select, version {…} other {…}}`: the words in the inner braces are yours to translate; the keywords (`plural`, `select`, `one`, `other`, `version`, …) stay. `#` is the number.
- Tags `<b>…</b>`, `<code>…</code>`, `<kbd>…</kbd>`: keep them around the words they mark. What is inside `<code>` (a command, a file) stays as it is.
- Keys and shortcuts (Ctrl+F, Alt+Shift+P, Esc, `(m)`, `(t)`), TeX commands (`\label`, `\begin{document}`), file names, `` {`} `` and `{?}` (keys drawn as keycaps).
- A message that starts or ends with a space, “ · ” or “, ” is a piece added to another one: keep that space or punctuation.
- Product names: PhiTeX, ⚡ Instant, Overleaf, Shelf, TeX Live, the engines’ names.
