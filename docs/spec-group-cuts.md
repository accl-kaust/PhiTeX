# Cuts at group closes (2026-11-26)

Status: **off in release 1.0.5** (the code removed from the release, no
switch left); on dev, from 2026-12-11, with the rule of "1.0.6: what
stays open is the document's" below, which is the fix for 1.0.6. The
sections after it are the design as first built (`Run::group_cut` in
`crates/engines/tex/src/cut.rs`, tests `cuts::group_cut_*`) and the
fixes tried before. The placement race it exposed at eight threads is
fixed in defuse (see "The relocation race"); that fix stays in 1.0.5.

## 1.0.6: what stays open is the document's (2026-12-11)

### The rule

A brace group's or a box's close inside one macro's expansion (rule 2
below) is a cut only where **nothing a macro still being read opened is
left open**: no group of the run's (`Level::opener`, now recorded for
every group, `\begingroup` too) and no conditional
(`Run::cond_openers`, recorded at `\if...` beside `if_codes`) whose token
list (`Input::toks_open` at its open) still has tokens to read
(`Input::toks_left`). Groups and conditionals opened at the text, by an
expansion that has ended (an environment's `\begin`) or carried in by a
continuation may stay open. Everything else is the rule as built.

Why it does not multiply nodes: a close inside a macro's own group or
conditional is a step of that one command's work. The cuts that made
tkz-tab and the icon manuals slow were all of that kind (traced with
`PHITEX_CUT_TRACE`, which now names the macros being expanded):

- KOMA's `\scr@sect` opens a `\begingroup` and calls `\@hangfrom`'s
  `\hbox{{#1}}` and `\selectfont`'s `\size@update` inside it: 890 and
  700 cut events in tkz-tab's clean build; tkz-tab's examples are
  measured in `\tkz@layout`'s and `\tkz@measurecode`'s own groups (1300
  more); the TOC lines' `\scr@dte@tocline` inside `\l@subsection`'s.
- longtable's `\LT@make@row` closes a group inside its own `\ifx`: the
  group is there only once the `.aux` has the table's widths, so the
  cut appeared in the second round, and the rest and every node after it
  in the chain were made anew (tablericons and openmoji: their pass 2
  ran twice the runs; the same build with that cut alone left out ran
  24.8 s against 42.5 s). A group inside a macro's conditional exists on
  some data only: refusing it is what keeps the cuts the same between
  rounds, the property "Why no bar" asks of the rule.

beamer's are kept: `\beamer@calculateheadfoot` measures the footline at
the frame's level, nothing open; `\beamer@setuplinks` runs the `.nav`
loop inside the `beamer@frameslide` environment, opened by `\begin`
(an ended expansion), no conditional open. lineno's numbered lines and
longtable's head (`\LT@start`, `\LT@get@widths`) are cut too, and gain.

### Two fixes of what a continuation carries (same branch)

- A page parameter changed since the run's last candidate goes across
  the cut (`State::pp_dirty` in the continuation's misc, the rest makes
  the marker), instead of the refusal of d1e966cb5 (12-06, tikz-cd's
  `{\topskip\z@\null}`). That refusal had already taken the beamer gain
  away on dev: `\beamer@calculateheadfoot` sets `\vsize` before the
  `.nav` loop's group in every frame, so it was no cut (insert 6.7 s
  against 4.7 s before it). Test
  `cuts::group_cut_carries_a_page_parameter_changed_since_the_candidate`.
- The next list id a continuation carries is what its open lists need,
  not the run's count of the lists it made: 1400 of 4004 continuations
  re-encoded in tkz-tab's clean build differed only there, and their
  rests ran again for nothing.

### Measured (n11, fastdev, clean builds unless said; seconds)

`dev`: group cuts at every close (d277e43b4); `off`: the same binary with
group cuts off (1.0.5's choice); `new`: this branch. Every PDF of a case
is the same in all three.

| case | dev | off | new |
|---|---|---|---|
| lab3 deck, frame inserted, -j1 | 6.64, 6.66, 6.64 | 7.29, 7.23, 7.23 | 5.06, 4.98, 4.97 |
| lab3 deck, frame inserted, -j8 | 7.41, 5.99, 6.56 | 7.81, 7.99, 7.73 | 4.47, 4.17, 4.48 |
| lab3 deck clean -j1 | 29.7, 29.7, 29.7 | 30.1, 30.0, 30.0 | 28.2, 28.2 (one 37.6) |
| lab3 deck clean -j8 | 22.8, 22.7, 22.1 | 23.5, 22.4, 22.8 | 20.2, 20.0, 20.4 |
| tkz-tab -j1 (xelatex) | 121, 111 (14.3k runs) | 93.0, 92.4 (7.9k) | 77.9, 68.7 (5.7k) |
| tablericons -j1 | 36.6, 36.8 | 27.3, 27.1 | 25.5, 25.2 |
| openmoji -j1 | 49.1, 48.8 | 35.7, 35.5 | 33.7, 33.9 |
| lineno -j1 | 86.1, 86.0 (97k runs) | 70.5, 70.8 (77k) | 39.3, 39.1 (44k) |
| amsldoc -j1 (5 runs) | 1.92-1.93 | 1.87-1.89 | 1.86-1.87 |
| amsldoc -j8 (5 runs) | 2.50-2.60 | 2.04-2.13 | 2.03-2.13 |

(The icon manuals end with an error on n11, the Shelf's packages older
than the documents' icons: the same error and PDF in all three. The
gate's numbers are the CI image's.)
## Off in 1.0.5, and why

Group cuts made a clean build of many documents much slower at one
thread, enough to fail the gate. Each cut is a node that reads its
working set again, and in documents whose macros close many small
brace groups and boxes in their expansions the cuts multiply. Measured
on the gate's corpus (clean builds, the CI image, mc EPYC 9754):

| document | with group cuts | without |
|---|---|---|
| tkz-tab `-j1` | 173 s, 13.6k runs | 96 s, 5.3k runs |
| the icon manuals (tablericons, openmoji, ...) | 30-40 % slower | |
| lineno `-j1` | 91 s | 118 s |
| the 112-page beamer deck, one frame inserted, `-j1` | 4.6 s | about 7.4 s |

tkz-tab at `-j1` flips at the gate's 300 s limit on GitHub's runners.
What is given up is what group cuts were made for: the beamer frame
insert (`bench/group-cuts`) goes back from 4.6 s to about 7.4 s at
`-j1`, as before them; lineno's `-j1` clean build, which they made
faster, goes back from 91 s to 118 s. Release 1.0.5 takes that trade.
The fix for 1.0.6 must cut where a moved read is (the `.nav` loop, the
footline measure) without a node at every small group a package's
macros close.

## Why

A piece of the document's text was cut only where its state is easy to
name: a paragraph end at depth 0 (a slice end), a page-builder candidate,
its text's end (`Run::text_cut`), a closed engine scope, a `\write18`.
Inside one macro's expansion there was no cut: everything a command
expands to is one node. When one read inside that expansion moves, the
whole expansion runs again.

Beamer shows it at its worst. Each slide's `\beamer@setuplinks` runs
`\dohead`, a loop over every `.nav` entry; it reads the entry count and
every entry. Each frame's `\beamer@calculateheadfoot` typesets the
footline to measure it, and that reads `\c@framenumber` and the total.
One inserted frame changes those reads in every frame, so every frame
ran again whole (2.5 s and 0.3 s of the 7.2 s insert on the 112-page deck).
Both reads sit inside a group that closes before the frame's real work:
`{... \dohead}`, `\hbox{{... footline}}`.

## Rule

A level of the run's own that closes is a cut, its input going on,
where:

1. the run is a document piece (`exec` or `resume`, the document's text);
2. the level is a brace group (`{`, `\bgroup`) or a box (`\hbox`,
   `\vbox`, `\vtop`), opened in a macro's expansion (a token list
   pushed by a macro call), and that list is still being read at the
   close: the group lies within one expansion (`Input::toks_open`,
   `Input::toks_going_on`; token lists are numbered as pushed). Not a
   `\begingroup` scope, not a group opened at a line's brace or across
   expansions (an environment's `\begin` and `\end`), never math, an
   alignment, an insert or the output routine;
3. no bar of commands (the text cut's `cut_min`): see "Why no bar";
   `cut_min = u64::MAX` (never) still turns every cut off;
4. what stays open is only groups of its own that own no list (on the
   main vertical list, as at a forced candidate inside groups,
   `Run::cuttable_here`), so the continuation carries no list, only the
   groups' bindings. A box appended to a vertical list at its close is no
   cut (`Run::box_end_in`): it is an item for the page, and the candidate
   after it ends the run under that rule's spacing. Cut there, every
   `\hbox` line a macro set on the main list was a run of its own (403
   rests for 8 pages in `pages2::a_page_read_after_pages_fired_in_a_group_ends_the_run_at_the_last`).
   A box set by `\setbox` is still a cut;
5. the state is nameable: `Run::open_state_refusal` (no scan, read-back,
   alignment, math, finisher, second pass, scope effect, ...), no
   children but the ones a cut keeps, no insertion pending, nothing on
   the main list since the last candidate, no `\csname` look-up put off,
   and more than blank input left.

No environment, package or macro is named anywhere.

## State across the cut

The cut is the text cut's, at no candidate (`Run::text_cut` flag; the
fold takes the last candidate passed, `Run::fold_here`). The rest is a
`Resume` placed after the piece, its continuation the field
`cont:<piece>:k` (`Run::cont_encode`), which already carries everything
a candidate cut inside groups needs:

- the input: every token level's rest (the expansion in progress, the
  `\aftergroup` tokens the close just put back), line and file levels,
  the text's rest;
- the open groups: the nest's levels and the state table's saves and
  local bindings, stamps and group numbers by order only (a loop that
  ran more iterations inside the closed group makes the same
  continuation);
- the conditionals open, and the counters.

Engine scopes are unchanged: the piece closes only its own groups (a
scope's close is a `Close` effect and already ends the run,
`Run::end_at_close`). The rest runs in the same scope as the piece.

The closed group's local bindings are gone at the cut. A loop's counter
and `\iterate` are not in the continuation, so the piece that ran the
loop again hands over the same continuation, and the rest stands unless
a global it reads changed.

## Why no bar, and why not every close

Measured on n11, `-j1` unless said (release build, rule toggled in the
same binary; seconds):

| rule | deck clean | deck insert | amsldoc clean j1 / j8 |
|---|---|---|---|
| none (dev) | 29.3 | 7.1 | 1.85 / 2.2 |
| every close, no bar | 28.0 | 4.4 | 2.9 / 5.8 |
| bar 3000 since the run's start | 29.8 | 6.7 | - |
| bar 1000 since the run's start | 51 | 5.3 | - |
| bar 200 in the closed group | 49 | 4.9 | - |
| one expansion, any group, no bar | 27.6 | 4.4 | 2.7 / 4.9 |
| one expansion, brace or box, no bar (this rule) | 27.1-29.5 | 4.4-5.0 | 1.9-2.2 / 2.4-2.6 |

- A bar of commands moves the cut with the work before it. The `.nav`
  loop runs empty in a clean build's first round and full in its second,
  so the cut appears in round 2 and every slide's pictures and finishers
  are made anew (deck clean build 1.5-1.8x).
- Every close cuts LaTeX's `\begingroup` scopes too: one at every
  paragraph's start (ltpara's `\group_begin: \tex_par:D \group_end:`),
  `\@ifundefined`, keyval: 3017 cuts in amsldoc, each a node that
  re-reads its working set (j1 +40%, j8 2x).
- Brace groups and boxes inside one expansion: 234 cuts in amsldoc; the
  deck keeps `\beamer@setuplinks`'s `{...\dohead}` and
  `\beamer@calculateheadfoot`'s `\hbox{...}`.

Deck insert at -j8: 7.9-9.6 s on dev, 3.7-4.1 s with this rule.

## Cost

Hot path: a level's close compares its group code and, for a brace
group or a box with a numbered opener, walks the input's levels; a
group's open records its opener the same way. The command loop tests a
flag once per command. para4000's edit and clean times are unchanged.

## Results (n11, after the race fix, against dev at the same base)

The 112-page lab3 deck, a frame inserted (seconds, three interleaved runs):

| | dev | group cuts |
|---|---|---|
| insert -j1 | 7.32, 7.32, 7.75 | 4.60, 4.65, 4.79 |
| insert -j8 | 7.41, 8.07, 7.85 | 4.18, 3.57, 3.47 |
| clean -j1 | 38.9, 34.6, 30.7 | 37.2, 29.0, 29.4 |
| clean -j8 | 22.2, 23.3, 23.0 | 22.2, 21.6, 21.1 |

Shares, on dev with each read taken out of the deck by hand: without the
`.nav` loop (A) the insert is 4.82-6.12 s, without the footline measure
(D) 4.85-5.09 s. They are not additive: a frame ran again whole while
either read moved. With group cuts the deck without the loop takes no
less (4.87-5.22 s): A's cost is gone, and so is D's.

para4000, amsldoc, the TikZ doc (watch, six word edits each, `--shelf`):
edit medians the same within noise at -j1 and -j8 (para4000 12-14 ms,
amsldoc 16-21 ms, TikZ 6-7 ms). Clean builds the same but amsldoc at -j8,
2.61-2.66 s against 2.20-2.35 s: its group-cut rests run 40-60% more runs
(7.7-7.9 k to 10.7-12.6 k) and the node count varies from build to build
at -j8 (2180 and 2723 in two), every PDF byte-identical. Open.

amsldoc's clean build, six interleaved runs each (n11, seconds; nodes;
runs): -j1 1.69-1.80 on dev against 1.76-1.85 (1351 against 1554 nodes;
2725 against 3071 runs); -j8 1.87-2.14 against 2.36-2.54 (about 1880
against 2190-2370; 8.1-9.2 k against 11.0-13.2 k); -j16 2.30-2.42 against
2.71-2.94 (1860-2870 against 2350-3050; 10-14.7 k against 14.6-21.7 k).
At -j1 amsldoc takes 241 group cuts; at -j8 1400-1870 cut events, most
at closes a run reaches only on a guessed state (inside `\verbatim@font`,
`\@donoparitem`, `\endalign`, none at -j1): the rests they make are
remade or run again as the guesses are corrected. Tried, none within
noise of dev while keeping the deck's gain: reads inside the closed
group (non-selective: 233 of 241 closes have them), a cut only where the
placer has settled (no change), a hold of a placement while its placer
is to run again (no change), a minimum of commands inside the group
(amsldoc -j8 runs back to dev's at 400, but the deck's cut moves between
rounds: its clean build at -j8 3.7 s to 6.1-6.5 s), and
`Ctx::settled_here` at the close (see "A cut of the confirmed state").

## A cut of the confirmed state (tried, not taken)

The extra cuts at -j8 come from runs on a guessed state, which -j1 never
makes. The rule tried: a group close is a cut only where the run's state
is confirmed.

- Taken at the close, `Ctx::settled_here` (every node before settled,
  the page frontier past, the run's reads standing). Its first trial did
  not finish in 30 minutes, near idle, in a binary carrying two other
  experiments; alone, with the observe build and the release build, at
  -j1 and -j8, clean and insert, it finished every time (6 builds), and
  the no-finish did not come back. On the numbers it fails: at -j8 almost
  no frame of the deck runs on a settled state, so the clean build ends
  with few group cuts, its structure is not -j1's, and the insert loses
  the gain (deck2 -j8 clean 6.27 s against 3.67 s, insert 8.6 s against
  1.55 s). amsldoc -j8 runs 11.3 k against 13.8 k (dev 9.1 k), -j16 12.8 k
  against 15.8 k (dev 10.0 k): not dev's either.
- Realised later, once the run stood ("a re-split"): a run that stands
  is confirmed only after the fact, at a quiet point. A cut then needs the
  continuation at the close, and a record split at it; the engine has
  neither (a run's record is one, and the continuation is the state at
  the close), so the split is a run again: the piece up to the close
  and, as a new node, the rest. At -j8 nearly every piece's first run is
  on a guess, so that is about one more run of all text after each
  piece's first group close: more than the +17-19 % it would save.
- A cut that appears in a later round kept cheap (the rest keeping its
  pictures and finishers, so a rule on work done could move a cut
  between rounds): a node's parent is fixed at its making, and a
  placement's commit asks its parent (`ask_placer`), so the rest cannot
  take over the piece's children without a placement's parent becoming
  mutable across the engine. Not done.

So the -j8/-j16 clean-build cost of group cuts stands (amsldoc +17 % and
+19 %); -j1, the deck's gain and every PDF are as above.

Clean builds at many threads, the merged binary, six at once on 16 cores:
deck2 360 (180 at -j8, 180 at -j16), the lab3 deck 312 (156 and 156), no
wrong PDF. `DEFUSE_PLACE_LOG=1` prints every placement, kept check and
relocation (`place-log:` lines) in any build.

## The relocation race

At eight threads the frame insert gave a wrong PDF in about one edit in
four (deck2: 12 of 48; the lab3 deck: 4 of 12): the slides of one frame
out of order. In every failing run one page finisher stood after its
frame's later pieces instead of right after the piece its page ends at.

Cause (defuse `commit::relocate`), shown by a placement log of every
placement, keep and move: the frame's piece `P` places its continuation
`C`; the page loop places the finisher `F` after a piece of `C`'s chain
(`follow_after`). In the edit, `C`'s placer moved `C`; `relocate` lists
`C`'s subtree, the nodes standing under it by their anchor chain, `F`
among them, then lifts and lands them one by one. Between the listing
and `F`'s lift, the page loop's commit stored `F`'s new anchor (the
piece its page now ends at) and moved `F` there. `C`'s move then lifted
`F` from its new place and landed it under `C` again, with its anchor
elsewhere; nothing asked the loop again. The log of a failing run:
`F` kept under the old piece, then not kept (anchor the new piece),
moved after the new piece by the loop, then moved after the chain's
last node by the continuation's relocation, which had listed 17 nodes.

Fix: a node others placed under the moved node goes with it only while
its anchor chain still reaches the moved node when it is lifted, read
under its segment's lock (`lift`'s `under`). Every order of the two
moves ends where the placer put it: the placer stores the anchor before
it lifts, so a later lift by the other move sees it and leaves the node;
a lift by the other move first is followed by the placer's own lift,
which waits for the landing (`own_write`) and moves it on. No lock is
added and no commit waits for another.

Test: `relocate::a_node_its_placer_moved_while_another_move_listed_it_stays_where_its_placer_put_it`
holds the first move at the node's lift with `Engine::set_move_hook`
until the other placer's commit has moved it: red 3 of 3 before the
fix, green after. On the deck, the code before the rebase that showed
12 of 48 wrong showed 0 of 60 with the fix alone.

Repro: `bench/group-cuts/` (`deck2.tex`, a 27-frame beamer fixture with
overlay rows of pictures; `fixins.py` inserts a frame; `parfx.sh` runs
six watch builds at once, `J` threads each, and prints each build's
md5s). The clean build's md5 is `7930ee1ad4`, the edit's `ea27d8c13a`.

## A placement's placer changes (tried 2026-11-28, not taken)

The question: can a cut that appears, moves or goes in a later round be
made cheap, so that a rule which does not cut on guessed states (and so
does not depend on the thread count) keeps the deck's gain? The tried
design and what measuring it showed.

### The design

Invariant: a node is a placement of `p` exactly while its `parent`
names `p` (`Node::parent`, an atomic; `Node::owned_by`). A placer's
record lists its placements, but an entry whose node another placer
has taken over is stale and is ignored everywhere a record's placements
are read: matching (`match_placements`), a run's look-ups
(`Ctx::placed_keys_built`), answers to `Placed` reads, subtree and
children ends, relocation's subtree, `placements_pending`, removal.

A parent changes only by compare-and-swap from the placer it names, under
the node's `place_mx` (`Node::hand`), and the new placer lists the node
in its `inherit` under that placer's `inherit` lock (`commit::take_over`).
The removal of a placer detaches each child by the same compare-and-swap
(`Node::detach`), so exactly one of a take-over and a removal wins.
State machine of a child `c`: owned by `p` -> (take-over by `q`: CAS
`p`->`q`) owned by `q`, in `q.inherit` -> (a commit of `q` places it)
in `q`'s record -> ... ; or (removal of its placer: CAS `p`->DETACHED)
gone. No lock is held across two segments or two commits: the
`inherit` lock and `place_mx` are taken for a CAS and a push.

Three hand-overs, all in a placer `x`'s commit:
- adoption (a cut later than before, or none): a placement `x`'s own
  last run did not make is matched against `x`'s pool, the nodes
  handed to it and the placements of its last run's continuation chain
  (`commit::takeover_pool`), first those whose output its run read
  (`Product::adopt`, from the run's look-ups through the same pool);
  the placer it was taken from runs again;
- hand-down (a cut earlier than before, or new): a placement `x` no
  longer places goes to `x`'s new continuation, which runs again and
  places it or removes it;
- replacement: the placements of a placement made anew at the same
  index with the same operation go to the new node.

A node taken over is always relocated to where its new placer places
it (`relocate`); relocation's `lift` moves a node only while its placer
is still the one whose commit moves it (the same rule as the anchor
check of 7d1e86ac4). A record carries the placer its run read before
(`RunRecord::placer`); its reads before that placer are taken as reads
before the placer it has now (`RunRecord::reads_for`). A relocated node
whose record's reads all hold where it stands now commits that record
again (`Ctx::moved_run_stands`) instead of running.

Persisted graph: no format change. The parent is saved as it is at the
quiet point; a record's placer is its node's parent on import; `inherit`
is empty at a quiet point (every receiver runs before it).

Hot path: an atomic load per placement entry read; the pool is built
only for a placement no own entry matches.

### What it measured (n11, release-like `fastdev`, seconds)

The lab3 deck at -j1, the cut rule "a group close is a cut where the
group ran at least N commands" (`PHITEX_GCUT_MIN`, which takes amsldoc
back to dev's clean build at every N >= 50: -j8 2.0-2.1 against
2.3-2.6 with every close, -j16 2.4-2.6 against 2.96):

| N | lab3 clean -j1 | lab3 insert -j1 | lab3 insert -j8 |
|---|---|---|---|
| 0 (today) | 28.3 | 4.47 | 3.80-4.03 |
| 50 | 49.4 | 4.92 | 4.73 (dev) |
| 100 | 50.0 | 4.94 | 4.28-4.67 |
| 200 | 54.4 | 4.83 | 4.58 |

With the take-over in place the deck's pictures are taken over, not
made anew (deck2 -j8 at N=400: 575 take-overs, the new pictures 211,
as many as with every close), and still the clean build and the insert
are no cheaper (deck2 -j8 clean 6.1 s, as without the change; lab3 -j8
at N=100 35-44 s with it, 36 s without). Three reasons:

1. A cut that appears in round 2 makes a continuation whose text never
   ran as a node of its own: its first run is the whole text after the
   cut, which the piece ran in round 1. No record exists to keep; this
   is the re-split of "A cut of the confirmed state", and no parent
   change avoids it. It alone is most of the deck's clean-build cost.
2. A child taken over runs again anyway: a picture's view of its placer
   (`pic:` overlay, `Run::pic_locals`) is the bindings the placer's run
   made, and a run begun at the continuation has others than one begun
   at the piece's start (the parent list's length, `@currenvir` bound,
   the counter steps; 342 of 342 relocated nodes' checks failed on the
   deck, pictures and finishers alike).
3. Standing after a move is not sound in general: a run may decide on
   the structure around it without a read (`Ctx::alive`,
   `Ctx::ends_before`, `Ctx::placer_settled`), which a relocation
   changes. The engine excluded relocated nodes from standing for that
   reason, and the trial confirmed it is needed.

The trial binary also hung in 2 of 9 lab3 builds at -j8 with take-overs
on (0 of 3 with them off) and gave one wrong PDF in 7: a cycle of
take-overs and re-asks between a placer and its continuation chain,
not found. It is not merged; the code is on the branch `late-cuts`.

So the late cut is not made cheap by a mutable parent. Every rule that
lets the cut appear later than round 1 costs the deck's clean build
+70-90 % and part of the insert (4.8-4.9 s against 4.5 s at -j1), and
today's rule (every close, no bar) stays, with its amsldoc cost at -j8
and -j16. What would make a late cut cheap is a record that can be
split after the fact: the piece's run keeping its state at each group
close it passes (the continuation it would hand over), so that a cut
found later takes the rest's half of the record as the continuation's
first run. That is a change of what a run records, not of who places
whom.

## A record split after the fact (designed 2026-11-28, not built)

The cut that appears late is dear because the rest's first run is a run
of text the piece already ran (above). The idea: the piece's run keeps,
at each group close it passes that would be a cut but for the rule's
bar, a mark; a later run that cuts there gives the rest the second half
of the old record as its first run instead of running it.

### What a run would keep at a close it passes

A mark per candidate close (one that passes every refusal of
`Run::group_cut_refusal` but the bar): the lengths of the run's reads,
contributions and placements then, the length of the state's
definition log, and a fingerprint of the continuation (`Run::cont_encode`
hashed). Measured, `PHITEX_SPLIT_PROBE` (the encoding and hash made and
dropped at each such close, no group cut taken): amsldoc -j1 has about
250 candidate closes and its clean build is 1.70-1.71 s against
1.69-1.70 s without; para4000 has none. Keeping the marks is cheap:
under 1 % of the clean build, a few words a close.

### Why the second half cannot simply be the rest's first run

1. The continuation is not the whole state. A rest's run starts from
   the continuation (input, nest, open groups' bindings, conditionals)
   and reads everything else from the engine at its own place. The old
   run's second half used, besides its own reads, what its first half
   wrote globally and what its first half had read and kept in the run's
   table (`state::State::load_read`) without reading it again. For the
   second half to be the rest's run, every such value must equal what
   the rest would read at its place now: the first half's written
   globals as of the close (the definition log has the names, not the
   values then; the record has only final values), and every first-half
   read the second half went on using (the table does not say which,
   and the late cut exists because a first-half read moved: the `.nav`
   loop's). A sound check needs either a per-read use mark in the state
   table (the hot path of every look-up) or a fingerprint of the whole
   table at each candidate close.
2. The second half's products name the piece. The rest is another node,
   and what the old run made after the close is keyed by the piece's id
   and by counts from the run's start: its items are entries of the
   piece's `PITEMS` unit, which the page layer names as
   `Src::Piece { piece, item }` with the item's index in that unit, in
   the records of loop nodes and finishers; its own cuts further on
   define `cont:<piece>:<k>` and place `[flags, piece, k]` rests; its
   pictures' fields count pictures from the run's start
   (`pic:<hash>:<k>`). Taking them as the rest's means the client
   rewriting every product of the half from one node's identity to
   another's, and every reference other nodes hold to them. The engine
   cannot do that (ids inside values are integers to it), and in
   `phitex-tex` it is every place a piece's id or a run-relative count
   enters a value or a field name.
3. Keeping the piece as the second half (a new node before it for the
   first half, so the half's products keep their names) does not
   avoid it: the piece's text becomes the rest's (another operation and
   arguments, so by `RunRecord::made_from` no record of it stands), and
   its items unit would hold the first half's items too, which the new
   node now contributes.

So the split is not refused by its cost but by what a run's products
are: of a node, named by it. It would take a second representation of
a piece's products in `phitex-tex`, relative to a named split point
instead of to the piece, through the page layer, the pictures and the
continuations, and a sound check of 1. Not built; the cut rule stays
(every close, no bar).
