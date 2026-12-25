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
- A record is of a place: the load's node and the first text after it. Another
  document shares none of them today (below).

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

174 of the corpus's 262 loads are applied. The others say why:

| loads | why not |
|---|---|
| 52 | the run placed a `resume`: it was cut where a page fires. `article`, `IEEEtran`, `llncs`, `beamer`, `memoir` and others run `\onecolumn`, a `\clearpage`, near their end |
| 27 | no run of its own: the load before it took it |
| 7 | a fold of the vertical list from a node (`tikz`, `newtx`, `chemformula`) |

A document meets none of another's: a record is of the load's node and of the
text after it. In one cache one after another, no load of the corpus was
applied from another document's record.

What bounds what is left: acmart's class is 23,000 reads checked and 17,700
definitions and 5,500 PDF commands left again. Grail's class is 110,000 reads,
0.3 s, most of them answered by the format's own value, which is decoded only
to be compared.

## What the work found besides

- **A PDF left stale (fixed, `f302d68c0`; the same code is in v1.0.4, v1.0.5,
  main and dev, read there, not run).** An edit
  undone puts a node's record before its last back with no run
  (`Ctx::prior_run_stands`). The PDF commands it names had been pruned as
  named by nothing, the link then gave no file and said nothing: the PDF on
  disk stayed as it was from that edit on, for the rest of the session, the
  build reported as good. amsldoc, the third watch over one cache, at -j1:
  every time [57780]. After: the same history is right [57795].
  `Engine::may_be_contributed_again` gives pruning what such records name;
  test `commands_undone_and_back_are_still_linked`.
- **A load's commit was quadratic in what it defines** (`88e8adf6c`): the
  fields filed at the next hole were looked for in a list one by one, a fifth
  of the instructions of acmart's preamble with its load applied [57820]. Now
  by key.
- **A class's blank line is no place a page fires** (§994: nothing
  contributed): loads were cut there and their records were of the part
  before (amsldoc's class 285 of 800 definitions, hyperref 535 of 6,700).

## Next

1. Keep a run that ended at a cut: its `resume`'s placement and the
   continuation it carries, in the record. 52 of the 88 loads not applied, and
   the classes most documents use. (Not cutting them instead was tried: a page
   does fire there, and gudoc's PDF came out wrong, floats2col ran twice
   [57824].)
2. Records for any document: the node's number and the text after the load out
   of the record's key, its own node's id translated where a value holds it.
   Only then do records shipped ahead, with the format or in Shelf, serve a
   first build: made by building each class and common package once for a
   format, looked up by the load's text and its files' hashes as here, and
   checked read by read like any other. Not built.
3. A read answered by the format's own value checked by nothing on the line
   defining it, not by decoding the value (the engine's read of a
   definition's place, which must then also answer to a change of the
   environment): most of Grail's 0.3 s.
4. `\begin{document}` as a load: about 25 ms on acmart. Not done.
5. For edits, shorter chains, not threads: Grail's end-of-document rest and
   its output file written whole; then the runs on guesses at -j2 and up,
   which make edits slower than at -j1.

Not measured: the time of an edit with these changes (the gate's edit
histories and kinds are right, their times not compared), and the persisted
graph's sweep. Not made: records by the wasm core and the editors' sessions,
or by a build that keeps no graph.
