# Hindsight for the skeleton: ideal schedules, slices, what can be skipped (2026-12-25, branch `par106-hindsight`)

**Early version**: parts 1, 1b and 2 have numbers; part 3 (skip rules) and
part 5 (edits) are still being measured. Every number says whether it is a
**model** or a **measured build**. Tools: §6.

## 0. What the skeleton can use now

1. **Start states alone are not enough; the page layer's values are part of
   them.** Text reads a few values the output routine defines (`\count0`,
   `\vsize`, `\maxdepth`, `\if@newlist`, `\deadcycles`, the paragraph hooks,
   the page's marks). Grail -j8: 2842 ms with the text's own start states
   known, 1890 ms with these too (model). Predict them with the rest.
2. **No small set of predictions does it.** Predicting the whole start state
   at a few places of the text (7, 15) buys 10-25%; near-ideal needs it at
   every hundredth of the text or finer (§1.2). The skeleton must run the
   whole text, not reach a few checkpoints.
3. **What the start states really depend on is 7-42% of the body's run time
   and 28-47% of the preamble's** (§2). The spec's bar of 20% of the kept
   text's time is above the floor for amsldoc and Grail, near it for acm.
4. **First-use font fields are relations, not state to compute**: 9 000 of
   amsldoc's 21 900 start-state reads, 15 000 of acm's 26 500, 160 000 of
   Grail's 188 000. Treat them as "defined, the same whoever is first". They
   are also what makes Grail's later passes dear (§1.3).
5. **Values read back from the `.aux` are worth as much as the start states**
   on clean builds, and nearly all of it needs no page number (§1.3).

## 1. Ideal schedules (model)

Node times are measured in an observe build at -j1; a run starts at once,
stops at a read whose true definer has not committed, and goes on when it
has. Final pass only in 1.1 and 1.2. ms:

### 1.1 By what is known at the start

| doc | kept work | known | -j2 | -j4 | -j8 | -j16 | unbounded |
|---|---|---|---|---|---|---|---|
| amsldoc | 1339 | nothing | 1201 | 1197 | 1195 | 1195 | 1191 |
| | | text's start states | 750 | 518 | 423 | 417 | 409 |
| | | and what text reads of the page layer | 779 | 517 | 388 | 356 | 355 |
| | | every field (page layer's own reads too) | 688 | 370 | 217 | 150 | 149 |
| acm | 1468 | nothing | 1369 | 1367 | 1366 | 1366 | 1367 |
| | | text's start states | 957 | 929 | 919 | 915 | 908 |
| | | and the page layer's | 887 | 886 | 886 | 886 | 886 |
| | | every field | 781 | 773 | 773 | 773 | 773 |
| Grail | 7774 | nothing | 7548 | 7545 | 7544 | 7544 | 7546 |
| | | text's start states | 4419 | 3099 | 2842 | 2831 | 2819 |
| | | and the page layer's | 4083 | 2458 | 1890 | 1890 | 1890 |
| | | every field | 3984 | 2280 | 1570 | 1570 | 1570 |
| para4000 | 1244 | nothing, or the text's start states | 668 | 468 | 369 | 320 | 312 |
| | | every field | 653 | 358 | 211 | 137 | 103 |

acm is bounded by one package load (675 ms of 1468), Grail by the class load
(1379 ms) and the longest picture (1034 ms): part C of the design, not the
skeleton. With a commit and check cost of 10 / 60 us a node added, -j8 with
the text's start states known becomes 425 / 433 (amsldoc), 920 / 923 (acm),
2844 / 2848 (Grail).

### 1.2 How many predictions

The whole start state (the page layer's values too) predicted at k places
of the text, equal work between them, -j8 ms (fields a place needs):

| k | amsldoc (~1150) | acm (~2700) | Grail (~7000) |
|---|---|---|---|
| 0 | 1195 | 1366 | 7544 |
| 7 | 998 | 1215 | 5983 |
| 15 | 893 | 1138 | 5935 |
| 31 | 761 | 988 | 4590 |
| 63 | 596 | 960 | 3923 |
| 127 | 478 | 943 | 2852 |
| every piece | 388 | 886 | 1890 |

Why so many: a piece stops at its *first* missing read, so between two
places the text stays a chain, and the output routine's values tie one
stretch to the next. Left to pick the pieces itself (the runs that would end
too late, one after another), the oracle takes 584 of amsldoc's 1180 text
pieces, 294 of acm's 549 and 757 of Grail's 1126 to come within 10% of the
-j8 schedule.

Leaving one class of fields unpredicted, all others known, adds to the
unbounded schedule (ms):

| class | amsldoc | acm | Grail |
|---|---|---|---|
| scratch macros (`\reserved@a/c`, `\@let@token`, `\@tempa`) | 459 | 249 | 2757 |
| the list's end and the scope (`vlist:last`, `skind`) | 399 | 189 | 342 |
| paragraph protocol (`\everypar`, `\if@nobreak`, `\par`, `\if@inlabel`...) | 362 | 270 | 605 |
| counters | 133 | 140 | 1395 |
| fonts | 3 | 158 | 3163 |
| parameters (`\hsize`...) | 29 | 139 | 1135 |
| other macros | 256 | 245 | 4069 |
| citations, refs (final pass, their values known) | 0 | 0 | 0 |

No class can be left out. The scratch macros matter as much as any: a piece
begins by reading what the one before left in `\reserved@c`.

### 1.3 The loop-back passes

The November oracle took the final pass alone. With each pass's runs after
the pass before (their -j1 lengths), -j8 ms:

| read-back values predicted | start states | amsldoc | acm | Grail |
|---|---|---|---|---|
| none | waited for | 1489 | 2123 | 11524 |
| none | known | 719 | 1363 | 5539 |
| those the text decides (labels' and citations' texts, bookmarks) | waited for | 1379 | 1653 | 8385 |
| the same | known | 604 | 1195 | 3572 |
| all, page numbers too | waited for | 1311 | 1515 | 8126 |
| all | known | 536 | 1067 | 3381 |

- **Values computable without pages are most of it**: 1967 of the 2158 ms
  Grail can gain at -j8 with start states known, 168 of acm's 296, 115 of
  amsldoc's 183. Page numbers are the rest (contents lines, `lastpage`,
  `\pageref`). A label the reader prints without its page is counted with the
  text's.
- The class of a rerun is that of the value read back at the head of its
  chain of wakes. A run has one recorded cause, so a rerun with two is
  counted under one: the "text" rows are optimistic by those.

**Grail's 4.9 s** (*measured build*: accl 57693's -j8 profile build, the
runs on its critical path that the next pass redid: 4920 ms, 64 runs):

| ms | runs | what woke it in the next pass |
|---|---|---|
| 1866 | one picture | `\MT@font@list` changed |
| 1356 | one picture | the font macro of the 8 pt bold text font changed |
| 486 | one text piece | a write stream's contributions (`wstreams`) |
| 447 | one continuation, three passes | `\if@newlist`, then a citation, then a label |
| 206 | another, two passes | acro's list of pages |
| the rest | 57 runs | citations (`\b@...`), page items, `.out` |

So **3.2 of the 4.9 s are two pictures run again because the list of fonts
used so far changed** once the `.aux` was read back: first-use fields read
as state. Making them relations (append if absent) should remove it without
predicting any `.aux` value, if the pictures come out the same (being
checked; in November the first did and the second's output differed). In the
-j1 build the same two are 1034 and 784 ms.

amsldoc's 690 ms on its path (199 runs): 407 ms follow the contents file
(its lines move the page state of everything after them), 52 ms the
bookmarks, the rest citations, labels and floats' boxes.

## 2. The slices (model over a traced build)

`PHITEX_SLICE` records every command and expansion of every kept run: its
own time, what it read and which step wrote it, the step whose token list
it came from, the conditional it stands in, the nested expansions it used,
and, apart from the command that caused it, the work on a whole list
(breaking a paragraph, packing a box). The slice is everything the start
states depend on by data or control, over all pieces and into the preamble.

| doc | steps | start-state reads | slice of the body: steps, time | slice of the preamble: time | with every conditional its macros decide |
|---|---|---|---|---|---|
| amsldoc | 2.7 M | 70 000 | 16.2%, **19.7%** (190 of 963 ms) | 45.8% (154 ms) | 22.9%, 47.2% |
| acm | 4.3 M | 65 000 | 17.8%, **26.8%** (196 of 732 ms) | 47.0% (420 ms) | 30.5%, 50.5% |
| Grail | 51.8 M | 307 000 | 2.3%, **7.2%** (642 of 8956 ms) | 26.4% (745 ms) | 7.0%, 27.0% |
| cover | 30 M | 27 000 | 38.6%, **42.0%** (1969 of 4686 ms) | 28.2% (506 ms) | 47.9%, 30.7% |
| revtex paper | | | 29.4%, **43.8%** (233 ms) | 36.6% (84 ms) | |
| beamer talk | | | 27.3%, **33.8%** (431 ms) | 35.3% (303 ms) | |
| book (classicthesis) | | | 16.9%, **21.5%** (554 ms) | 39.3% (731 ms) | |
| thesis (uwthesis) | | | 15.9%, **16.8%** (42 ms) | 30.1% (11 ms) | |
| tikz-cd's manual | | | 31.7%, **36.4%** (1819 ms) | 27.8% (348 ms) | |

- The last column is the honest floor for an interpreter: the plain slice
  leaves out a conditional that turned out to change nothing, which only
  hindsight knows.
- Outside the slice almost whole: run set-up and publication (12-24% of the
  text's time on amsldoc, acm, Grail), paragraphs' characters, line
  breaking on amsldoc and Grail, box packing. **On acm 19 of 33 ms of line
  breaking is needed**: something reads a depth or a height it makes.
- **The slice splits**: its longest chain is 5.7-7.4x shorter than its work
  (amsldoc 37 of 278 ms, acm 39 of 222, Grail 123 of 874, the output
  routines' steps among it). So the skeleton itself can run in parallel, per
  field rather than per stretch of text. Counters kept as sums hardly
  matter: 298 of amsldoc's 21 900 reads.

## 5. Where the model is optimistic

- Dependences in a cycle are dropped (amsldoc 2093, acm 939, Grail 217, all
  between the output routines and the items around them).
- Commit and check costs are left out but for the rows that say so.
- A predicted value is there at time 0: the skeleton's own time is not in
  any schedule.
- The slice misses: a category code changed inside the run (read through a
  cache), what a step skipped by a false conditional would have written
  (the last column of §2 covers the macros of the slice), and 0.1-0.3% of
  dependences that could not be resolved. It has too much where a scan's
  look ahead reads a token it puts back.
- Shares of time are over a traced build (1.1-1.4x the untraced text time,
  the clock's own cost taken off).

## 6. Tools

- `PHITEX_HINDSIGHT=<file>` (observe): ported from branch `hindsight`; now
  with the loop-back pass of each commit and the read-back values that moved.
- `PHITEX_SLICE=1` with it (observe; `crates/engines/tex/src/slice.rs`): the
  steps, to `<file>.slice` and `<file>.names`. PDFs are byte-identical with
  and without it on all ten documents.
- `bench/hindsight/trace.sh` (accl job), `oracle.rs` (the model, one file, no
  crate), `loo.py` (rules learnt from the other documents),
  `nextpass.py` (later passes on a build's critical path, from
  bench/intermed's logs).
