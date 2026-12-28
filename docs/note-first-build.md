# A document's first clean build (2026-12-27)

Branch `par106-first`, on `par106-firstuse` (e5da37a27) with `par106-guide`
merged. Nothing is kept from an earlier build of the document; the packages'
loads are (they are the packages', not the document's).

## What ran again, and why

`bench/par106/who.sh` gives, run by run, the field that refuted it, who wrote
it and what the run cost. At the base, -j8 (mc 104964; the logs double the
times, so read the shares):

| | amsldoc | acm |
|---|---|---|
| runs, nodes kept | 9512, 1368 | 3582, 614 |
| CPU, -j8 and -j1, ms | 9968, 1912 | 9177, 3293 |
| a value not final yet, runs / ms | 2669 / 3193 | 1079 / 2345 |
| the final value, runs / ms | 1614 / 1808 | 750 / 2026 |
| node gone or taken, runs / ms | 2797 / 1546 | 531 / 717 |
| waits and the frontier, runs / ms | 575 / 498 | 193 / 129 (frontier) |
| run again by the next pass, runs / ms | 249 / 884 | 259 / 1267 |
| the runs kept, ms | 1617 | 2048 |

The fields are the text's own chain (`vprof`, `skind`, `cs:par`, `toks:12`,
`cs:if@nobreak`). In time, the first pass is 60% of either build, the passes
after it the rest, and those ran nearly one node after another.

## The rules

1. **A guide's starts are the first pass's** (`start::first_pass_done`). They
   are let go before the first loop-back is published. Every later pass asks
   only what moved, on a whole state.
2. **After the first pass, what stands past the frontier is the last pass's
   state**, and most of it is this one's. A node that ran then runs on it, at
   most three times a pass (`sched::on_last_pass`), and only then waits for the
   frontier.
3. **A routine gives back the registers of the numbers an `\insert` names**
   (`Run::name_insert`, field `insclass:<n>`) and of those whose box it set,
   not of every number it set, and in the numbers' order. With `\count0` among
   them no two pages' give-backs were equal, so no guess of one ever held and
   each page waited for the routine before it. (The name asked of a number
   whose box was set too, the first routines ran again as the first footnote
   named `\footins`: acm -j1 +3.5%, accl 59063.)
4. **A register changed only in groups closed since is stepped as one never
   written** (`State::only_read`): hyperref's `{\advance\c@page\m@ne ...}` had
   made each routine's `\c@page` a value, where it is one more than whatever
   reaches it.
5. **In a later pass the page loop goes on on its guess** while the last four
   guesses held (`Ops::give_back_streak`).

With the guide (`PHITEX_GUIDE=1`, still off otherwise):

6. It is not used for a text that may have pictures, one of `pic::PICS` being
   defined at `\begin{document}`: it cannot say what a picture leaves without
   making it. It ends with nothing said, and the build goes on as with none.
   Grail is then no slower (it was 25%).
7. The page loop does not go on on a guess where most miss (lineno's routine
   gives other lines back at each line: 1400 runs of 193 routines, now 250).

Why this does better than docs/note-guide.md: there the guide sped the first
pass alone, and its own rules held on into the later ones, where they cost acm
and Grail what the first pass had gained. Rules 2 to 5 speed the later passes,
guide or not.

**Why the guide is off.** With it `floats2col_routines_run_once_per_fire` runs
194 pages' routines 800 to 1500 times at -j8 (213 allowed; 194 without). The
float macros read and extend lists the output routine changes; the guide does
not run the routine, a quarter of its starts are refuted (one in twenty in
amsldoc), and all are given before the first is checked. Tried: done with once
one start in eight is refuted (too late, nothing gained); ended at the text's
n-th word to the routine, a penalty under -10000 (right for that text at n <=
4, but amsldoc has six on its title pages and lost its gain). What would do: the
guide told, field by field, what a routine defines, before the text reads it.

Tried and dropped: a page guessed shipped after a dead cycle where the last one
was, the two-column case (Grail 5.35 -> 5.9 s, accl 59046; acm the same); the
page loop guessing in every later pass (acm and Grail slower); a run's reads
looked at from its 2nd, 8th or 20th tick, not its 64th (no change, accl 59019);
a guide that ends at the first picture and not before it (Grail 6.2 against
5.5, accl 59020).

## Walls, s (accl 59140, medians of 9, base and new in turn)

`base` e5da37a27, `new` this branch, `guide` with `PHITEX_GUIDE=1`. All 324
PDFs are equal over the three and -j1, -j8, -j16.

| | base | new | guide | new / base | guide / base |
|---|---|---|---|---|---|
| acm -j1 | 1.829 | 1.841 | 1.841 | 1.007 | 1.007 |
| acm -j8 | 1.289 | 1.166 | 1.213 | 0.90 | 0.94 |
| acm -j16 | 1.393 | 1.294 | 1.250 | 0.93 | 0.90 |
| amsldoc -j1 | 1.368 | 1.381 | 1.379 | 1.010 | 1.008 |
| amsldoc -j8 | 1.382 | 1.375 | 1.010 | 0.99 | 0.73 |
| amsldoc -j16 | 1.426 | 1.400 | 0.967 | 0.98 | 0.68 |
| Grail -j1 | 8.750 | 8.797 | 8.818 | 1.005 | 1.008 |
| Grail -j8 | 5.719 | 5.377 | 5.358 | 0.94 | 0.94 |
| Grail -j16 | 5.821 | 5.483 | 5.524 | 0.94 | 0.95 |
| para4000 -j1 | 1.498 | 1.500 | 1.510 | 1.001 | 1.008 |
| para4000 -j8 | 0.472 | 0.474 | 0.482 | 1.00 | 1.02 |
| para4000 -j16 | 0.460 | 0.462 | 0.466 | 1.00 | 1.01 |

## What is left

- **amsldoc's index**: about 65 `resume` nodes in one chain, 1.4 ms of run and
  0.3 ms of commit each, 125 ms on end in the first pass (after makeindex, so
  the guide has ended) and 60 again in the last. Each reads some 700 fields for
  a few entries.
- **acm's long runs**, one behind the other in each pass, as TeX has them:
  `\begin{document}` 40 ms (reads the `.aux` and `.out`), the title 36 ms
  (`pdf:objnum`, which the outlines move), the last page's routine 46 ms
  (145 000 commands: hyperref's strings for the PDF's info, run at each of 3 to
  4 runs of that page). A run that went on from where the moved read was
  (docs/spec-resume-moved-read.md, branch `mresume`, not merged) would save
  most of it. Then the link, 56 ms.
- `skelrun.rs`'s `EFFECTS`, a list of LaTeX's names, is used by the measuring
  modes `PHITEX_SKEL_MODE=least` and `boxes` alone, never by a build.

## Correct

Clean builds with `PHITEX_END_CHECK=1`, each PDF against a -j1 build's, 0 bad:
acm, amsldoc and para4000 400 each at -j8 (mc 105101) and -j16 (mc 105110),
Grail 400 at -j8 (accl 59078, with the guide asked for and refused) and -j16
(59148); with the guide acm and amsldoc 400 each at -j8 and 200 at -j16 (mc
105143). `a_fonts_expansion_list_reader_does_not_run_again_when_a_first_ask_moves`
fails now and then at -j8, at the base too (300 runs each, mc 105167: base 1,
the merge of the guide 4, this branch 4): not found out.

## The guide by default: first not (2026-12-28, 3f194cb74)

Three rules on what the guide may say (`guide::wrong`, `guide::defined`):

- A field a routine leaves otherwise than the guide has it is answered by no
  more starts, unless the routine leaves it as it found it (`\if@newlist`).
- A refuted start strikes a field off where a routine defines it.
- A field no routine defines is struck off once it was wrong in one start of
  sixteen, three at least: floats2col's `\@currbox`, made of the routine's
  `\@freelist`. Struck off at the first wrong answer, `\parindent` and
  `\leftskip` cost every later paragraph of amsldoc its start: 1.08 to 1.10 s,
  not 1.03 to 1.04.

Walls, s, medians of 9 (accl 59484; dev 053056072, this branch, and with the guide):

| | dev -j8, -j16 | without | with |
|---|---|---|---|
| amsldoc | 1.385, 1.434 | 1.367, 1.392 | 1.034, 0.984 |
| acm | 1.264, 1.333 | 1.188, 1.333 | 1.220, 1.253 |
| Grail | 5.659, 5.812 | 5.329, 5.549 | 5.318, 5.594 |
| para4000 | 0.475, 0.462 | 0.474, 0.457 | 0.482, 0.471 |

What keeps it off:

- floats2col runs its routines more than 213 times in 2 builds of 40 at -j8 and
  8 of 40 at -j16, at most 353; without the guide in none of 80 (mc 105467, a
  commit with one more rule, since taken out). Before these rules it was 568 to
  2778 in every build. Ten builds showed none over: too few to tell.
- acm -j8 is 3 to 5% slower with it in each of five jobs. Not for the waiting:
  `PHITEX_GUIDE_WAIT=0` 1.210, with it 1.204 (accl 59448; amsldoc 1.301 and
  1.044). Nor for its first routines run side by side: held back until one had
  given something back, 2.203 and 2.223 s, 2.098 without the guide (accl 59468,
  a slower node). Letting go what waits where the front is level with the guide
  gave nothing either. The cause is not known.
- para4000 -j16 is 3% slower.

No run over more documents of the corpus was made, nor the 400 builds each.

## The guide by default, again: not yet (2026-12-29)

Off unless `PHITEX_GUIDE=1`; one function decides, `api::guided`, and gives no
guide where the pieces are given an earlier build's states.

What was found:

- **The page loop went on past a routine on a guess where starts were given**, as
  if the text on them rested on no routine. acm's first six pages' routines ran
  side by side, each doing the 75 ms that is the first one's, and corrected one
  another: its 2 to 5% at -j8. The loop waits now as without the guide.
- **Reads a start had answered were never asked of the line once their field was
  struck off** (13 of amsldoc's nodes in 1 build of 12 at -j16, the PDF right, the
  graph an edit starts from not; mc 105515, found by the end check). A start
  answers for the same fields all its life now (`Trail::has`; test
  `start::a_field_struck_off_is_asked_where_it_was_answered`, red without; amsldoc
  -j16 400 builds, 0 bad, mc 105523). Part of what the guide seemed to gain was
  this: floats2col's "0 of 160 builds over 213" (mc 105494) and some of
  amsldoc's.
- A node asked for its start just before the guide came to it, and whether the
  guide would come just after, had neither the start nor the wait and ran twice
  (`start::the_text_waits_for_its_guide`, 5 in 2000, then 0 in 6000, mc 105505,
  105506).

floats2col with the reads asked, builds over 213 runs for 194 pages:

| | over | most runs |
|---|---|---|
| each start asked as the front comes to it (mc 105528) | 133 of 160 | 1723 |
| a field's readers called back together (mc 105535) | 20 of 60 | 245 |
| the guide gives up where it is wrong of a field in one start of 16 (mc 105543) | 21 of 80 | 235 |
| and takes every start back (mc 105575) | 6 of 70 | 241 |
| every routine held till the text before it is asked (mc 105546) | 0 of 80 | 211 |

The last costs Grail 23% (6.55 s, 5.31 without the guide; accl 59562): its pages wait for
all the text behind a slow picture. Cause: without a guide a piece that reads the
float lists waits at the page loop's frontier for the routine, a hole the loop
stops at; on a start it runs, and its wrong lines are on pages made before the
text comes to it. It gives up early, after 1 to 26 routines in most builds, and the
reruns come after: something of the pieces run till then stays.

Walls against no guide, 12 builds each (accl 59565, before every start was taken
back, which only a build whose guide gives up does; amsldoc's, acm's and Grail's
do not): amsldoc -j8 0.77, -j16 0.76; acm 1.02, 0.96; Grail 1.00, 1.00; -j1 within
1%. para4000 1.02, 1.02, for a look at each of its 4000 nodes for its
`\begin{document}`, now at its text (not measured again). Few threads (accl 59533,
before the reads were asked): amsldoc -j2 0.94, -j3 0.79, -j4 0.76; acm 1.02 at
most; Grail 0.98.
