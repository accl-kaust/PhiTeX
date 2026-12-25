# Hindsight for the skeleton: ideal schedules, slices, what can be skipped (2026-12-25, branch `par106-hindsight`)

Every number says whether it is a **model** or a **measured build**. Tools
and jobs: §7. Where the model is optimistic: §6. This replaces the early
version of the same day; what it had wrong is in §8.

## 0. What the skeleton should do, and not do

1. **Skipping by rule does not reach the 20% bar.** With paragraphs, plain
   inline formulas, pictures and a table of harmless macros learnt from
   *other* documents skipped, 62-82% of the text's time is left on eight of
   nine real documents (Grail: 17.5%, its pictures; §3). The floor with
   hindsight is 1-39%, 55% for beamer (§2). The gap is macro code that turns
   out not to matter, which no rule tried here can tell beforehand.
2. **Do not count on every read being right.** 90-99.8% of the start-state
   reads come out right without the learnt table, 83% on amsldoc, but a
   piece needs all of its own: pieces wholly right hold 6% (Grail) to 97% (cover) of the
   text's time. Check each value and go on from the settled one: with errors
   forgotten after 16 pieces amsldoc goes from 83% to 97% of reads (§3).
3. **Never skip**: displays (labels, `\@currentlabel`, counters), boxes
   (70-95% of reads right: they are measured), and a formula with an
   environment, `\label`, `\footnote` or `\tag` in it.
4. **Predict the page layer's values with the text's** (`\vsize`,
   `\maxdepth`, `\count0`, `\if@newlist`...): Grail -j8 2672 -> 1727 ms,
   beamer 1211 -> 962 (§1.1).
5. **A few checkpoints are not enough**: amsldoc -j8 819 ms with none, 686
   with 7, 508 with 31, 314 with 127, 270 with all (§1.2).
6. **First uses (fonts) are relations, not state**: 42% of amsldoc's
   start-state reads, 55% of acm's, 85% of Grail's.
7. **The skeleton can itself be parallel**: the longest chain of the text's
   slice is 1-14% of its work, 37% on the revtex paper (§4). By field it
   does not split: the fields' slices are mostly the same code.
8. **For edits it buys little beside a clean build** (§5): most on
   amsldoc's paragraph and definition, nothing on Grail's paragraph.

## 1. Ideal schedules (model)

Node times are measured in an observe build at -j1; a run starts at once,
stops at a read whose true definer has not committed, and goes on when it
has. 1.1 and 1.2 are the final pass alone. ms:

### 1.1 By what is known at the start

| doc | work | known | -j2 | -j4 | -j8 | -j16 | unbounded |
|---|---|---|---|---|---|---|---|
| amsldoc | 923 | nothing | 824 | 820 | 819 | 819 | 817 |
| | | text's start states | 514 | 352 | 288 | 283 | 278 |
| | | and the page layer's values it reads | 536 | 358 | 270 | 245 | 244 |
| | | every field | 473 | 255 | 152 | 103 | 103 |
| acm | 1252 | nothing | 1169 | 1167 | 1167 | 1166 | 1168 |
| | | text's | 834 | 811 | 803 | 800 | 795 |
| | | and the page layer's | 776 | 775 | 775 | 775 | 775 |
| | | every field | 682 | 680 | 679 | 679 | 679 |
| Grail | 7411 | nothing | 7210 | 7207 | 7207 | 7206 | 7208 |
| | | text's | 4234 | 3007 | 2672 | 2662 | 2649 |
| | | and the page layer's | 3885 | 2371 | 1727 | 1727 | 1727 |
| | | every field | 3799 | 2204 | 1429 | 1429 | 1429 |
| course cover | 3725 | nothing | 3664 | 3660 | 3660 | 3660 | 3660 |
| | | text's | 3008 | 2786 | 2685 | 2656 | 2525 |
| | | and the page layer's | 2795 | 2310 | 2168 | 2117 | 2117 |
| | | every field | 2766 | 2287 | 2135 | 2078 | 2078 |
| para4000 | 1188 | nothing, or the text's | 633 | 440 | 345 | 298 | 294 |
| | | every field | 619 | 335 | 193 | 122 | 95 |

The other five at -j8, nothing / text's / and the page layer's / every
field: beamer talk 1684 / 1211 / 962 / 522, revtex paper 365 / 169 / 146 /
83, book (classicthesis) 2844 / 1404 / 1008 / 679, thesis (uwthesis) 211 /
109 / 101 / 59, tikz-cd's manual 3323 / 713 / 583 / 514.

Bounds the skeleton cannot move: acm's longest run is 590 ms (a package
load), Grail's 1250 (the class) and 1028 (a picture), the cover's 1724.

With 10 / 60 us a node for commit and check, -j8 with the text's start
states known: amsldoc 290 / 299, acm 804 / 807, Grail 2673 / 2679, para4000
365 / 465. Only para4000, with 6900 nodes, feels it.

### 1.2 Which predictions, how many

**There is no small set.** To come within 10% of the -j8 schedule with the
text's start states known, the greedy choice along the critical path takes
868 of amsldoc's 1180 pieces (2154 fields), 294 of acm's 549 (3692), 751 of
Grail's 1126 (9677). (The count is not sharp: at -j4 and -j16 amsldoc takes
about 550.)

The whole start state, the page layer's values too, at k places with equal
work between them, -j8 ms:

| k | amsldoc | acm | Grail |
|---|---|---|---|
| 3 | 802 | 1045 | 6147 |
| 7 | 686 | 1037 | 5707 |
| 15 | 605 | 969 | 5670 |
| 31 | 508 | 905 | 4550 |
| 63 | 395 | 834 | 4453 |
| 126-127 | 314 | 818 | 2639 |
| every piece | 270 | 775 | 1727 |
| fields a place needs | 1100-1300 | 2500-3000 | 6800-7400 |

One class left unpredicted, all others known, adds (ms, unbounded):

| class | amsldoc | acm | Grail |
|---|---|---|---|
| scratch macros (`\reserved@a/c`, `\@let@token`, `\@tempa`) | 312 | 208 | 2653 |
| the list's end and scope (`vlist:last`) | 263 | 152 | 324 |
| paragraph protocol (`\everypar`, `\if@nobreak`, `\par`) | 224 | 218 | 567 |
| other macros | 182 | 206 | 3949 |
| continuations | 127 | 49 | 32 |
| counters | 97 | 118 | 1340 |
| parameters | 18 | 114 | 1100 |
| fonts | 2 | 131 | 3097 |
| page | 0 | 87 | |
| references, citations | 0 | 0 | 0 |

The rows do not add up: a piece stops at its first missing read, so any one
class nearly restores the chain.

Dearest single pieces to leave out (ms lost | what it reads <- from where):

| doc | ms | reader | fields <- definer |
|---|---|---|---|
| amsldoc | 68 | a package load | `\@ifstar`, `\new@ifnextchar`, `\@tempc`... <- the load before |
| | 23 | a package load | `\reserved@c`, `\l@ngrel@x`, hook lists <- the loads before |
| | 14 | the text's first piece | `\reserved@c`, `\@currname`, the file stack <- the contents' piece |
| Grail | 796 | the piece of a figure | `\hsize`, `\Hy@levelcheck`, font macros <- the piece before |
| | 788 | a picture | a table of made boxes, font macros <- text and pictures before |
| | 788 | another picture | two font macros, hooks <- the piece before, the preamble |
| | 340 | another picture | the formula font, `\mathrm`... <- the preamble |

Leaving single fields out everywhere: amsldoc `\reserved@c` 238 ms, then
the file stack (`\@filelist`, `\@currname`...) about 90 each; acm
`vlist:last` 263, `\reserved@c` 99, `\if@inlabel` 76.

### 1.3 The loop-back passes

Each pass's runs after the pass before, -j8 ms, by which values read back
from the `.aux` and its kin are predicted: none; those the text decides
(label and citation texts, bookmarks); all, page numbers too.

| doc | waited for: none / text's / all | start states known: none / text's / all | share of the gain that needs no page |
|---|---|---|---|
| amsldoc | 1020 / 959 / 905 | 505 / 426 / 371 | 59% |
| acm | 1797 / 1421 / 1303 | 1174 / 1048 / 940 | 54% |
| Grail | 10945 / 8022 / 7767 | 5215 / 3378 / 3191 | 91% |
| cover | 6230 / 4321 / 4254 | 5125 / 3172 / 3157 | 99% |
| beamer | 2669 / 2762 / 2212 | 1965 / 2085 / 1410 | none |
| revtex | 596 / 454 / 423 | 382 / 255 / 220 | 78% |
| book | 4465 / 4036 / 3448 | 2765 / 2474 / 1884 | 33% |
| thesis | 290 / 272 / 239 | 193 / 170 / 137 | 41% |
| tikz-cd | 4146 / 4015 / 3949 | 1047 / 952 / 897 | 63% |

(Beamer's middle column is above its first: a first pass with the right
values costs more than the one without, and its reruns follow page numbers
all the same.) A rerun is counted under the value at the head of its chain
of wakes; one with two causes is counted under one, so the middle columns
are optimistic.

**Grail's 4.9 s** (*measured*: accl 57693's -j8 profile build; the runs on
its critical path that a later pass redid, 64 runs, 4920 ms):

| ms | what | woken by |
|---|---|---|
| 1866 | a picture | `\MT@font@list` changed |
| 1356 | a picture | the macro of the 8 pt bold text font |
| 486 | a text piece | a write stream's contributions |
| 447 | a continuation, three passes | `\if@newlist`, a citation, a label |
| about 265 | two more continuations | acro's list of pages |
| about 500 | 57 runs | citations, page items, bookmarks |

**3.2 s are two pictures run again for first-use font fields.** In the
traced -j1 build the first came out the same in definitions, contributions
and output: reading first uses as a relation would save it. The second's
definitions and contributions came out the same and its output did not, so
that rerun may be needed; I have not looked at what differs. amsldoc's 690
ms (199 runs): 407 follow the contents file, whose lines move the pages
after it, 62 a float's box, 46 the bookmarks, about 40 citations and labels.

## 2. The slices (model over a traced build)

`PHITEX_SLICE` records every command and expansion of every kept run: its
own time, what it read and which step wrote it, the step whose token list
it came from, the conditional it stands in. The slice is what the start
states depend on by data or control, back through the preamble; first uses
are relations.

| doc | body: slice's share of steps, time | with every conditional its macros decide: time | preamble: time | the same |
|---|---|---|---|---|
| amsldoc | 13.3%, 17.4% (126 of 726 ms) | **21.4%** | 42.0% | 43.8% |
| acm | 9.9%, 20.4% (115 of 566) | **23.2%** | 45.9% | 49.1% |
| Grail | 1.7%, 5.8% (518 of 8860) | **6.3%** | 24.7% | 25.8% |
| cover | 0.5%, 1.1% (52 of 4602) | **1.3%** | 26.0% | 28.9% |
| para4000 | 15.3%, 6.6% (52) | **6.6%** | | |
| beamer | 25.9%, 31.4% (359 of 1141) | **55.4%** | 35.9% | 37.2% |
| revtex | 22.2%, 36.8% (105 of 286) | **39.0%** | 36.0% | 38.1% |
| book | 11.8%, 16.9% (384 of 2271) | **19.0%** | 38.4% | 39.6% |
| thesis | 11.1%, 12.7% (26 of 205) | **16.4%** | 29.3% | 30.9% |
| tikz-cd | 20.1%, 25.2% (1122 of 4448) | **35.3%** | 25.6% | 27.9% |

The bold column is the floor for an interpreter: the plain slice drops a
conditional that decided nothing, which only hindsight knows. With first
uses as state it is up to 7 points more than the plain slice (acm 26.3%, revtex 43.3%).

Of the output routines' own time, 14-47% is in the slice
(amsldoc 57 of 122 ms, Grail 132 of 414, beamer 504 of 1117).

## 3. What can be skipped (model)

Time outside the slice, ms: publication and run set-up amsldoc 170 of 726,
Grail 828 of 8860; assignments 84 and 1838; conditionals (amsldoc) 88; macro
calls 72 and 1738; line breaking only 17 and 40, box packing 6 and 16.
**Typesetting is not where the time is**, except in pictures.

Rules that need no knowledge of the document. A read counts as right if no
skipped step is in its slice, which is stricter than an equal value. *H* =
no publication, paragraphs' characters and line breaking, inline formulas
with no environment, label or note in them, pictures. *Table* = the macros
called 30 times or more in at least two of the **other nine** documents and
never needed there (535-921 macros); so each table row is a hold-out.

| doc | time left: floor (§2) | no publication alone | H | H + table | reads right, H | H + table |
|---|---|---|---|---|---|---|
| amsldoc | 21% | 77% | 66% | 62% | 83.2% | 83.2% |
| acm | 23% | 82% | 67% | 64% | 94.8% | 94.8% |
| Grail | 6% | 91% | 18% | 17.5% | 96.3% | 95.1% |
| cover | 1% | 90% | 89% | 82% | 99.8% | 99.3% |
| beamer | 55% | 88% | 80% | 70% | 95.8% | 95.8% |
| revtex | 39% | 85% | 73% | 70% | 91.1% | 91.0% |
| book | 19% | 85% | 82% | 79% | 94.9% | **62.0%** |
| thesis | 16% | 79% | 70% | 67% | 98.4% | 98.4% |
| tikz-cd | 35% | 87% | 84% | 75% | 90.1% | 90.1% |
| para4000 | 7% | 69% | 11% | 11% | 100% | 100% |

- **The table is not worth it**: 0.5-10 points of time, and on the book it
  takes the reads right from 95% to 62%. A looser one (macros needed in up
  to 1% of their calls) leaves 54-80% and gets 55-95% of reads right.
- H was shaped while looking at these documents (the exception for
  environments in formulas came from amsldoc's errors); only the table is a
  true hold-out.
- **Wrong values spread, then die**: a wrong `\par` or `\if@nobreak` is
  taken over by piece after piece. If the skeleton goes on from settled
  values, so that a mistake is forgotten 64 / 16 pieces later, H gets
  amsldoc 89 / 97% of reads right, acm 98.7 / 99.4, Grail 98.8 / 99.5,
  revtex 92 / 95, tikz-cd 95 / 98. Pieces wholly right then hold 69% of
  amsldoc's time and 90% of Grail's at 16. That assumes settled values come
  at that distance, which is the scheduler's to show.
- Pictures alone: 21.5% of Grail's time is left, every read right.
- What breaks H: amsldoc, `\ignorespaces` after `\end` looking past the
  skipped paragraph; Grail, `$` toggles; the book, characters at a
  paragraph's end.
- **Boxes must not be skipped** though it pays most (beamer 18% left,
  tikz-cd 16%, cover 23%): 70-95% of reads right.

## 4. The slice's shape (model)

| doc | the text's slice, ms | its longest chain | with the output routines' steps |
|---|---|---|---|
| amsldoc | 126 | 17 | 183 / 21 (8.7x) |
| acm | 115 | 14 | 135 / 24 (5.7x) |
| Grail | 518 | 35 | 650 / 40 (16x) |
| cover | 52 | 5 | 69 / 18 (3.9x) |
| beamer | 359 | 3 | 863 / 91 (9.5x) |
| revtex | 105 | 39 | 124 / 39 (3.1x) |
| book | 384 | 11 | 537 / 47 (12x) |
| thesis | 26 | 2 | 37 / 4 (8.3x) |
| tikz-cd | 1122 | 82 | 1167 / 82 (14x) |

- It splits along the text, not by field: amsldoc's eight classes need 509
  ms one by one and 126 together. One shared slice, cut by dependence.
- **Closed forms are not worth building for this**: counters as sums and
  appends are 298 of amsldoc's 21908 reads, 438 of Grail's 188002, and
  taking `\advance` as a sum moves amsldoc's chain from 21.0 to 20.9 ms.

## 5. Ideal edits

A paragraph put into the middle, a `\section`, a letter put into the
preamble's most used short definition. Model: the edit's own runs, -j8.
Measured: release build in one watch session, wall from the event, median
of three (amsldoc's heading and definition from job 57764, the rest from
57773).

| edit | runs' work | ideal -j8: waited for / start states known / read-back too | unbounded, both known | measured -j1 / -j8 / -j16 |
|---|---|---|---|---|
| amsldoc paragraph | 162 | 111 / 45 / 45 | 33 | 162 / (155) / (154) |
| amsldoc heading | 196 | 124 / 101 / 96 | 88 | 211 / 135 / 141 |
| amsldoc definition | 398 | 261 / 164 / 147 | 143 | 430 / 329 / 369 |
| Grail paragraph | 53 | 51 / 50 / 50 | 50 | 55 / 61 / 59 |
| Grail heading | 758 | 590 / 536 / 519 | 519 | 699 / 588 / 600 |
| Grail definition, first time | 3590 | 3271 / 1883 / 1937 | 1937 | 3429 / - / - |
| the same again (pictures kept) | | | | 778 / 515 / 545 |

- Today's -j8 is near the ideal for runs that wait for definers. More comes
  from predicted start states only where many pieces rerun side by side
  (amsldoc's paragraph 111 -> 45, its definition 261 -> 164).
- Grail's heading is bounded by a few long runs (output routines,
  continuations), its paragraph by one chain of 50 ms.
- The numbers in brackets include builds that **failed**, see below.

**A bug met on the way.** On amsldoc, some builds after an edit end with
"PhiTeX made no output file for the 44 pages shipped: the pages' writers ran
before every page had finished": the old PDF stays, or a wrong one is on
disk after the edit is taken back, and the next process starts failed from
the saved cache. It is not this branch's:
`bench/hindsight/lostpdf.sh` gives the same counts in every try on `par106`
(0226d23e8), on `dev` (bfcca171a), on the
released **v1.0.5** and here: a -j1 session on a new cache is
fine (0 of 19 builds failed), a -j8 session going on from its cache fails 9
of 19 builds and has a wrong PDF on disk after 7 of its taken-back edits, a
-j16 session after that starts failed (13 of 19). A -j16 session on
a new cache failed none of 31 builds in three tries, so it seems to need a
session that goes on from a saved cache. The cause was not looked for.

## 6. Where the model is optimistic

- Dependences in a cycle are dropped (amsldoc 2093, acm 939, book 1801,
  tikz-cd 9414, Grail 217).
- Commit and check cost nothing but in the rows that say so.
- A predicted value is there at time 0: the skeleton's own time is in no
  schedule.
- The slice misses a category code changed inside the run (read through a
  cache), what a step skipped by a false conditional would have written
  (§2's bold column covers the slice's own macros), and 0.1-0.7% of
  dependences that were not resolved. It has too much where a look ahead
  puts a token back.
- Shares of time are over a traced build, the clock's cost taken off.
- Node times come from jobs alone on their own cores, other jobs on the
  node: from one dump to the next totals moved by up to 45%, shares by one
  or two points. Trust the ratios more than the ms.

## 7. Tools, and what was checked

- `PHITEX_HINDSIGHT=<file>` (observe): ported from branch `hindsight`, with
  the pass of each commit and the read-back values that moved.
  `PHITEX_SLICE=1` with it (`crates/engines/tex/src/slice.rs`): the steps.
- `bench/hindsight/`: `trace.sh` (dumps, reports), `oracle.rs` (the model),
  `loo.py` (hold-out tables), `nextpass.py` (§1.3's measured table),
  `edits.sh`, `edits.py` (§5), `cross.sh`, `lostpdf.sh`, `check.sh`.
- Jobs: 57754 (dumps, §§1-2, 4), 57763 (rules), 57773 and 57764 (edits),
  57766 (cross-check), 57693 (the measured baseline, not mine).
- All ten documents' PDFs have one md5 in the warm, dumped and traced builds
  of a job. November's `hindsight.py` on the same dumps gives the same -j8
  ideal: para4000 345 / 346 ms, amsldoc 819 / 819, acm 1167 / 1167.
- fmt and clippy are clean with and without observe (57793). The tests of
  `phitex-defuse` and `phitex-tex`: 660 pass, 1 fails
  (`latex_pictures_pending_while_their_paragraph_runs_ask_it_once`), the
  same one as on `par106` (57781); one lint fix came after that run.

## 8. What the early version had wrong

- "Nearly all" of the read-back values' worth needs no page number: true of
  Grail and the cover only (§1.3).
- The cover's slice was 42%: every assignment had been chained through
  `\afterassignment`'s empty cell. It is 1%.
- Relations for first uses would save both of Grail's pictures: shown for
  one.
