# The preamble in parallel, and how edits scale with threads

Part C of the parallel design (docs/spec-skeleton.md): what an edit gains
from threads, and the preamble. Timings: accl, base (`f4865a5eb`) and new
interleaved on one node, node-local disk, medians of 5, PDFs compared at
-j1/-j8/-j16; job ids in brackets. Scripts: `bench/par106/`.

## Edits have next to no parallel slack

Edit to PDF, base, median ms (runs / busy ms, profile build) [57818, 57819]:

| edit | amsldoc -j1 | -j2 | -j4 | -j8 | -j16 | Grail -j1 | -j2 | -j4 | -j8 | -j16 |
|---|---|---|---|---|---|---|---|---|---|---|
| a letter | 18.6 (5/8) | 23.1 | 22.7 | 15.4 (5/8) | 20.9 | 42.8 (2/38) | 44.4 | 43.2 | 42.1 (2/35) | 42.9 |
| a word | 17.8 (5/8) | 23.0 | 23.0 | 22.2 (5/7) | 22.7 | 43.1 (2/37) | 45.9 | 44.9 | 45.4 (2/36) | 43.8 |
| a sentence that moves lines | 221.7 (209/222) | 313.5 | 372.1 | 301.2 (309/325) | 342.3 | 248.0 (52/300) | 306.3 | 319.0 | 311.6 (124/416) | 298.9 |
| a paragraph inserted | 51.9 (55/56) | 61.7 | 55.2 | 59.6 (44/104) | 67.0 | 758.9 (135/771) | 804.1 | 857.8 | 859.9 (141/918) | 864.9 |
| a heading | 68.1 (25/75) | 83.0 | 67.3 | 67.5 (27/85) | 67.8 | 420.5 (89/463) | 492.5 | 442.4 | 462.1 (95/526) | 438.2 |
| a \cite removed | 34.7 (14/24) | 44.5 | 37.2 | 44.8 (15/40) | 44.7 | 218.4 (14/288) | 222.6 | 221.8 | 219.4 (13/325) | 221.0 |
| a definition the body uses | 24.4 (9/13) | 36.6 | 36.6 | 37.8 (10/14) | 37.4 | 761.1 (333/1047) | 779.1 | 846.7 | 901.1 (355/1536) | 964.3 |
| a package option | 255.3 (213/253) | 328.2 | 397.8 | 311.8 (223/276) | 362.4 | 114.7 (25/210) | 147.4 | 154.4 | 142.3 (47/284) | 155.6 |

No kind gets faster with threads; those with many runs get up to 1.4 times
slower at -j8 (amsldoc's sentence 222 to 301 ms, Grail's 248 to 312), by
runs on guesses (Grail's sentence 52 runs at -j1, 124 at -j8).

The bound, whatever the scheduler: work over span at -j1, the span from the
engine's own logs (`slack.py` [57822]). At least, each run after the commit
that woke it; at most, after every earlier commit of a field it reads:

| edit | amsldoc: work, work/span | what the chain is | Grail: work, work/span | what the chain is |
|---|---|---|---|---|
| letter, word | 7 ms, 1.0 | the paragraph | 26 ms, 1.0 | the paragraph 13, the output file 13 |
| sentence | 152 ms, 1.2-1.3 | rests of pieces 93 | 153 ms, 1.2 | rests 70, output 44 |
| paragraph | 46 ms, 3.6-5.2 | finishers 5, paragraph 2-7 | 466 ms, 1.3-1.7 | rests 207-248, output 51 |
| heading | 48 ms, 1.2 | rests 22, finishers 9 | 261 ms, 1.1-1.4 | rests 146-213 |
| \cite | 20 ms, 1.4 | link 5, paragraph 4 | 130 ms, 1.0 | rests 71, output 39 |
| definition | 11 ms, 1.0 | paragraph 6 | 634 ms, 2.5-2.8 | finishers 110-119, output 94 |
| option | 173 ms, 1.2-1.3 | rests 97, load 17 | 67 ms, 1.8 | rests 15, output 11 |

Two cells have slack: Grail's definition (634 ms of work, 230-250 of span)
and amsldoc's inserted paragraph, whose work is 46 ms. Everything else is a
chain, and gets faster only by a shorter one: Grail's end-of-document rest
(115 ms, run up to six times for one inserted paragraph) and its output file,
written whole at every edit (13 ms in the logged build for a letter, 39-94
where pages move).

## The preamble: a load applied from its kept run

This lowers build time at every -j. It is not scaling: work is left out, none
is spread, and a build with it gains no more from cores than one without
(Grail 10.30 s at -j1, 8.05 at -j8, 8.08 at -j16 [58203]).

`pkg_predict` is on in the CLI since 2026-10-23 (`Session`; only the
engine's own default is off: docs/scaling-2026-11.md says otherwise). It
did nothing for acmart because the preamble is one load, so there is nothing
to run beside it, and because that load never got a record: a comment line
after the class counted as text it had taken, and a class with a blank line
was cut there, the record being of what came before.

So loads are memoised instead (`crates/engines/tex/src/pkgmemo.rs`). A
load's run is a function of its reads: kept are every read with a digest of
its answer, and all the run left (definitions, contributions, its PDF
commands). In a later build where every read answers the same, what it left
is left again and no command runs. It is exact by construction: a read that
differs runs the load. A run that did anything the record cannot say is not
kept, and says why (`PHITEX_PKG_TRACE=1`). `PHITEX_MEMO_CHECK=1` runs every
load whose record holds and compares what it left with the record.

- Records are made when the build has been told of, in the worker that saves
  the graph, or at a watch's idle; never on a build's wall. A build that keeps
  no graph, and the TeX Live compatible commands, make none (they apply those
  there are).
- Kept beside the format, `FORMAT.pkgmemo/`, up to 4 a load within 16 MB
  (acmart's class 12.7 MB, amsmath 0.3).
- A record serves any document in which its reads answer the same (below).

Clean builds, seconds, acclnode04 [57901] at `b2de0288e`; "preamble": the
document with an empty body, one page, the process's start and end in it:

| | base -j1 | new -j1 | base -j8 | new -j8 | base -j16 | new -j16 |
|---|---|---|---|---|---|---|
| acmart sample, preamble | 1.256 | 0.620 (0.49x) | 1.281 | 0.585 (0.46x) | 1.275 | 0.621 |
| acmart sample, whole | 3.575 | 2.915 | 3.002 | 2.398 (0.80x) | 3.136 | 2.479 |
| Grail, preamble | 4.016 | 1.994 (0.50x) | 3.953 | 2.227 (0.56x) | 3.894 | 2.277 |
| Grail, whole | 18.972 | 16.698 | 15.484 | 13.698 (0.88x) | 15.606 | 13.654 |
| amsldoc, preamble | 0.480 | 0.327 (0.68x) | 0.542 | 0.363 (0.67x) | 0.568 | 0.365 |
| amsldoc, whole | 2.218 | 2.060 | 2.635 | 2.479 (0.94x) | 2.929 | 2.659 |

With no records on either side (base, new):

| | -j1 | -j8 | -j16 |
|---|---|---|---|
| acmart, preamble | 1.254, 1.205 | 1.272, 1.219 | 1.270, 1.236 |
| acmart, whole | 3.566, 3.534 | 2.971, 3.020 | 3.171, 3.087 |
| Grail, preamble | 3.972, 3.852 | 3.928, 3.959 | 3.918, 3.955 |
| Grail, whole | 18.918, 18.804 | 15.659, 15.225 | 15.666, 15.080 |
| amsldoc, preamble | 0.475, 0.485 | 0.516, 0.523 | 0.566, 0.561 |
| amsldoc, whole | 2.207, 2.210 | 2.678, 2.679 | 2.885, 2.796 |

Level but for amsldoc's preamble at -j1, 10 ms (2 %) slower, the ranges just
touching. para4000, no load in it, is level [57845, at `d9b21729b`]. One PDF
a document in every column at every thread count.

The bar (acmart's preamble at most 0.5x at -j8, never slower at -j1) is met;
"no slower without records" but for those 10 ms.

Exactness: over the 69 documents of the research corpus, pdfLaTeX and
XeLaTeX, every PDF at -j1 and -j8 is the one built without records, and in
the checked builds each of the 358 loads whose record held left the same when
run [57916]. The whole gate is green [57903-57915]. (That the PDFs are right
is not enough: the first check found lists ordered by a store's ids in the
kept runs, every PDF right.)

Of the corpus's 262 loads 249 are applied in a second build of their
document, at -j1 and -j8, and the 507 checked left the same when run [58129]
(174 before a load cut where a page fires was kept). Not kept: 7, a fold of
the vertical list from a node (`tikz`, `newtx`, `chemformula`), and 2 with no
run of their own; the last 4 had no record to apply and were not looked into.

**When a record is refused.** Only by reads made once all the text before the
load has run. Till 2026-12-26 a load read first and asked after whether any text
before it was still to run: a piece above the class committing between the two
refused the record for good, on a read the piece had just changed
(`vlist:since`), and the commands ran (Grail's class at -j8: 1.27 s, 2.18
million commands). Where the text above was still to run, the load ended with
nothing, which withdrew what it was predicted to define, and the loads after it
ran one after another. Now it asks first, reads, and where text is still to run
stops with its predictions standing.

**Why the class is still one run.** Applied, Grail's class is 97 ms of
checking its 110,000 reads and 23 ms of leaving its 33,500 definitions, then
about 50 of its commit, at -j1. The loads after it run meanwhile on its
predictions, whose values are made on seven threads before the nodes are.

What bounds what is left: acmart's class is 23,000 reads checked and 17,700
definitions and 5,500 PDF commands left again. Grail's class is 110,000 reads,
0.3 s, most of them answered by the format's own value, which is decoded only
to be compared.

## A record of one document in another

What made a record one document's own, and what was done:

| what | now |
|---|---|
| 52 loads, most classes among them, ended at a cut (`\onecolumn` near a class's end) and were not kept | the rest a run places is in its record, and placed again (`Memo::rest`) |
| a class cut there had taken the line after it, only looked at for an optional argument | that line is left to the rest, with what was read of it (`Run::leave_peeked`, `take_peeked`) |
| `\jobname`, read by every load (expl3 keeps it on its stack of files) | in a load, one token until its characters are looked at (`defer::job_symbol`); a load that does look depends on it |
| `\pdfcreationdate`, and the date of the job's own files (hyperxmp, in acmart's class): another in every build | in a load, `D:`, a symbol for each digit and the zone read alone (`defer::date_symbols`): a digit is read only where TeX compares it with a digit or counts with it; a load that passes the date on serves any time in the same zone offset |
| the list of files the job writes | asked only whether the file opened is in it |
| the load's node number, in what it leaves | nodes are named by load, not by line: the k-th load has the same id in every document (`Engine::push_named`, `pkgmemo::names`) |
| the byte its text starts at | in the key only if the run used it (`Run::at_used`) |
| whether that is the file's first byte: a comment above `\documentclass` refused the class's record of a document that begins with it | in the key only of a line that is not ASCII, which a byte order mark may begin (`pkgmemo::line_words`) |
| how `\jobname` begins (`\@ifnextchar"` on it: hyperxmp, in acmart's class) | `\futurelet` to the name's symbol is its first character, which `\ifx` asks through a projection: itself, or that it is a letter or a digit (`Mean::JobFirst`, `Run::job_first_is`); used any other way, the name is read |
| `\jobname` as an argument ended by a control sequence | the symbol whole: no character of a name is one (`Run::sym_arg`) |
| the first token of the line after it, looked at for a date's `[` | in the key, a control word by its name alone: before any of `{ [ \ %` and a blank it is the same word, by the category codes the run read as it took the line (`Run::note_word_ends`), its record's reads like any other |
| the date of `\jobname.log` (hyperxmp under XeTeX) | the job's clock, whatever the name |

Nothing is translated or guessed: a record is applied where every read answers
the same, as before.

First build of document B after document A of the same class was built in the
same cache (`pairs.sh`; short generated documents; dev `d54b1d608`, which has
all of the above but this section, against `7ac7aa259`), as new/base at -j1,
-j8, -j16; medians of 9; one PDF a document. Every one of these builds, repeated
with the graph off, ran all its nodes (76 to 221) at each -j, and gave the same
PDF [58198]:

| class | same packages [58199] | more definitions between them [58200] | another package first [58201] | comments between them [58202] |
|---|---|---|---|---|
| article | 0.69 0.61 0.54 | 0.69 0.72 0.70 | 1.02 1.02 1.03 | 1.01 1.02 1.07 |
| article, options | 0.69 0.65 0.58 | 0.69 0.72 0.71 | 1.02 1.02 1.03 | 1.00 1.02 1.04 |
| acmart | 1.01 0.97 1.01 | 1.00 1.00 0.99 | 1.03 1.02 1.01 | 1.01 1.00 0.99 |
| IEEEtran | 0.69 0.66 0.60 | 0.69 0.70 0.70 | 1.00 1.02 1.03 | 1.01 1.03 1.03 |
| llncs | 0.70 0.57 0.63 | 0.71 0.72 0.76 | 1.02 1.06 1.04 | 1.00 1.04 1.04 |
| beamer | 0.75 0.76 0.80 | 0.75 0.74 0.76 | 0.77 0.74 0.75 | 1.00 1.01 1.01 |
| memoir | 0.64 0.60 0.58 | 0.63 0.65 0.64 | 0.84 0.86 0.87 | 1.00 1.02 1.02 |
| elsarticle | 0.95 0.89 0.91 | 0.96 0.94 0.98 | 1.02 1.00 1.04 | 1.00 1.02 1.04 |
| revtex4-2 | 0.74 0.65 0.65 | 0.77 0.74 0.75 | 1.02 1.05 1.04 | 1.00 1.01 1.02 |
| article, XeLaTeX | 0.75 0.67 0.60 | 0.75 0.74 0.77 | 1.01 1.02 1.03 | 1.00 1.05 1.04 |
| acmart, XeLaTeX | 1.01 0.99 1.00 | 1.00 1.00 1.01 | 1.05 1.04 1.04 | 1.01 1.01 1.01 |

[58199] ran on a busy node, its -j8 and -j16 ranges wide.

**Cores do not make these builds faster.** With the records, article takes
0.226 s at -j1, 0.220 at -j8 and 0.222 at -j16 [58200]; acmart 1.010, 1.048
and 1.047. That is so in the base too (0.327, 0.305, 0.317).

Where the records mostly do not hold, a first build is level at -j1 (0.99x to
1.01x) and slower at -j8 and -j16 by 0 to 3 % (article, llncs, revtex4-2 and
the two XeLaTeX ones, another package first, medians of 25 [58290]). Small,
the same way in nearly every row; where it goes was not found.

What refuses the others:

- A package loaded before. The load then finds other register numbers
  (`\count10` to `\count21`), another `\@filelist` and other hooks: hyperref
  after another package has some 100 such reads. Only the class's record holds
  then, which is much of the work in beamer and memoir and little in article.
- elsarticle: `\@filelist` after the class (its rest reads `\jobname.spl`).
  revtex4-2's class makes the name of `\jobname.rty`, looked for, character by
  character (LaTeX's `\set@curr@file`). acmart did too, till 2026-12-28 (the
  table above); the pair's first builds, before and after: 0.968 to 0.478 s at
  -j1, 0.942 to 0.429 at -j8 [59696].
- LaTeX's scratch macros: `\reserved@c` as the last `\newcommand` left it.
- A comment or a blank line in the load's own slice, or taken after it. The
  slice's text is in the key, as a run leaves its line's number in it in the
  log and the line counts. A blank line after the load is what its
  `\@ifnextchar` leaves in a scratch macro (`\par`, not the next command):
  another state, not only another text.
- The class line is the key, its options in it: two documents of a class with
  other options share no record of it.

In the research corpus, whose documents differ in more than one thing, a
document built after the others is served little: 5 of its 262 loads [58129].
Two documents of one template gain; two of one class need not. So records
shipped with the format or in Shelf would serve the class and little more,
until a load's registers are the same whatever came before it.

### Relative and nested records: the bound (2026-12-28, not built)

What if a load's record said what it leaves relative to what it found, or each
package inside a class had a record of its own? acmart's sample (sigconf), its
first build at -j8, 12 runs against dev `dc50dc532` [59845]; the two nested
rows are worked out from the shares below, not built:

| | whole document | preamble alone |
|---|---|---|
| no record | 1.454 s | 0.606 s |
| the whole class from its record | 1.113 s, 0.77x | 0.240 s, 0.40x |
| the packages inside from records | 1.22 s, 0.84x | 0.36 s, 0.59x |
| the same, applying them free | 1.17 s, 0.80x | 0.30 s, 0.50x |

(Of the class's 417 ms, 287 are packages another corpus document loads too;
applying a record costs 18 % of running the load [59865].)

Over the research corpus, each document meeting the records of the others
only (`bench/par106/relbound.py`, 254 loads [59865]): 5 are served, 80 have a
record of the same command that is refused, 173 have none. Two upper bounds:

- **Registers and appends serve 1 of the 80**, counting any list the load itself
  changes as an append and leaving out differences in the text after it. A
  refused record has 15 reads that differ in the middle case, and nearly all
  have `\@classoptionslist` among them. With the class's options asked as
  questions (is `draft` among them?) 14 to 17 more are served; about half need
  some 30 further names, each a relation of its own.
- **The 173 hold 916 packages (over 0.5 ms), 864 of them loaded by another
  document too**, 5.2 of the 12.5 s they run. That is by the file's name alone:
  a package's own record would be refused as the 80 are, so few would be
  served before the class's options are questions.

So: class options first, then nested records; registers and appends alone are
worth nothing.

## What the work found besides

- **A PDF left stale (fixed, `f302d68c0`; the same code is in v1.0.4, v1.0.5,
  main and dev, read there, not run).** An edit
  undone puts a node's record before its last back with no run
  (`Ctx::prior_run_stands`). The PDF commands it names had been pruned as
  named by nothing, the link then gave no file and said nothing: the PDF on
  disk stayed as it was from that edit on, for the rest of the session, the
  build reported as good. amsldoc, the third watch over one cache, at -j1:
  every time [57780]. After: the same history is right [57795].
  `Engine::named_off_line` (dev) gives pruning what such records name;
  test `commands_undone_and_back_are_still_linked`.
- **A load's commit was quadratic in what it defines** (`88e8adf6c`): the
  fields filed at the next hole were looked for in a list one by one, a fifth
  of the instructions of acmart's preamble with its load applied [57820]. Now
  by key.
- **A class's blank line is no place a page fires** (§994: nothing
  contributed): loads were cut there and their records were of the part
  before (amsldoc's class 285 of 800 definitions, hyperref 535 of 6,700).

- **An error lost.** A file read back that ends inside a command gives its
  error at every read-back. Where `\begin{document}` is a run of its own, in any
  document with a package, one was not told (`ReadBack` took it for a
  definition). pdfTeX gives two there, dev one [58126]. Fixed; test
  `latex_write_file_ended_after_a_package`.
- **Every load's record written out after every edit in which some load ran**:
  40 ms of Grail's `option` edit once its class ran uncut. Each is handed to
  the store once.

## Edits

Not slower: dev `d54b1d608` against `7ac7aa259`, every kind of edit on amsldoc
and Grail at -j1 and -j8, 9 sessions each, ranges overlapping [58204]. Step 1
against the dev before it, the same [58061].

## Next

1. The slice of a load without the comments around it, so that a comment is
   not its text: the cheapest gain left here.
2. A load that finds its registers elsewhere: an allocation read as "the next
   free one" and what it leaves given relative to it. Without it a package's
   record serves only the documents with the same packages before it, shipped
   or not.
3. A read answered by the format's own value checked by nothing on the line
   defining it, not by decoding the value: most of Grail's 0.3 s.
4. `\begin{document}` as a load: about 25 ms on acmart. Not done.
5. For edits, shorter chains, not threads: Grail's end-of-document rest and
   its output file written whole; then the runs on guesses at -j2 and up,
   which make edits slower than at -j1.

Not made: records by the wasm core and the editors' sessions, or by a build
that keeps no graph.
