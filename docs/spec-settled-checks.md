# Checked once, against settled values (part B of docs/spec-skeleton.md)

Branch `par106-settle`. Code: `crates/core/defuse/src/start.rs` and its call
sites. A client that gives no starts runs today's engine: every entry point
returns at one flag.

## 1. The perfect predictors (measures, test-only)

- **The whole graph** (`PHITEX_PERFECT=n`, `Engine::rerun_all`): a finished
  build's every node is run again from nothing in the same process, its last
  record standing as its prediction. Definitions, contributions, placements,
  claims and the page layer's fold are all predicted, all right. This is the
  engine's floor. `PHITEX_ANEW_LOOP=1`: the page loop folds from nothing
  too. `PHITEX_ANEW_HOLD=1`: the text is held at the page layer's frontier as
  on a clean build. `PHITEX_ANEW_STARTS=1`: with the starts of §3.
- **Start states across builds** (`PHITEX_STARTS_OUT=f`, then
  `PHITEX_STARTS_IN=f` in a new process): each node of a clean build but the
  page loop's own is given the state the same node (by operation and
  arguments) of a finished build started from. With them go the nodes that
  build found claimed (`Start::claimed`: kept, not run), its last loop-back
  values (`Engine::set_finals`: no pass is made for them) and the ids of its
  placed nodes (`Engine::set_ids`), so that a value naming a node names the
  same one. `PHITEX_STARTS_NOIDS=1`: without the ids and the fields that need
  them; `PHITEX_STARTS_NOFINALS=1`: without the loop-back values.
  `PHITEX_STARTS_TEXT=1` at the build that writes them: none for finishers.
  At one thread no start is used; the loop-back values are.
- The seeds of `seeded-r2`, ported (`PHITEX_SEEDS_OUT`, `_IN`).

## 2. Why not on the definers

A prediction filed for a definer (seeds) is replaced by the definer's first
commit, right or not, and every reader is asked again; and a definer the page
loop has not placed yet can hold no prediction at all. Kept on the **reader**,
a prediction needs no definer to exist, and what the definers make on the way
is nobody's business until it is final. It is also what the skeleton
computes: the state at each cut.

## 3. The design

A node may have a **start** (`Start`): field to value, as it reaches the node;
and what reaches another node that it reads at (`Start::with_at`), the value and
the node that defined it. It never says the scope depth, which rests on what
other runs close.

Values in a start must be the same in every build. A value that held a value
id, a number each store gives in its runs' order, made right starts wrong: a cut
file's lines are owned by their text's digest (`run::frames_owner`), and so are
`pages:used`, `pages:left` and a sealed line's head. Symbols go by number still,
and a file of starts carries their table.

| state | its reads of the start's fields | a change of one of them |
|---|---|---|
| **on its start** (`Node::on_start`), from its first run | answered by the start; no wait for a definer, no hold at the page frontier | passed over (`start::defers`) |
| **checked** | the line's | asks it again, as for any node |

Its reads of other fields, its siblings, contributions and placements are the
line's in both states and ask it again at once. What it defines, contributes
and places is filed at its commit like any run's, so its readers have it
meanwhile. Nothing is parked.

**Who checks it, and when.** One cursor (`Front`) stands at the first node of
the line that has not committed, or that the page layer has not passed. The
worker whose run's end lets it move moves it, over every committed node, a
few atomic loads a node; one at a time, and one that comes meanwhile leaves
a flag and goes on: nobody waits. Each node it passes is taken off its start
and queued; whichever worker takes it asks the line for the reads its start
answered (`start::verify`), no others, and where all hold nothing else
happens: no run, no commit, and the node was `Clean` all along. (Marked to run
again instead, it was a hole to the page loop, which parked at each one:
para4000 648 -> 1027 ms at -j8.) A read that moved makes it an ordinary rerun.

**A run at work is not thrown away** (`start::ask_at_work`). Where the cursor
comes to one, the run compares what it has read with the line at its next tick,
leaves its start and goes on, a run of the line from there. Past the page
layer's frontier the cursor does not come, and the layer may wait for a run that
goes round on a wrong start: where only runs on starts have been at work for
20 ms, the first of them on the line is asked. One that is right goes on on its
start; one still alone after 1 s is handed to the line. Only that a run ends
rests on these times, no result.

**Runs that make nothing.** A run on a start that panics, is stuck or meets a
node its start names that is not on the line yet (`Ctx::there`) is dropped and
kept until the cursor reaches it; so is a node said to be claimed. Neither is
an outstanding node meanwhile; a quiet point lets go what is left.

**Confirmed at once, refuted only by the final text.** The cursor passes a node
when everything before it has *committed*, so the checks run side by side and one
that holds confirms its start there and then. One that does not hold refutes the
start only where every node before it taken off its start is settled
(`start::settled_before`). Else the node is put back on its start and asked again
once they are (`put_back`, `ask_again`), the first on the line first; a quiet
point, where nothing is on its way, asks for good. Before this rule a right start
was refuted by what a wrong run above had left for a moment, and its rerun
refuted the next. A node the cursor stands at likewise keeps its start until the
text before it is settled. A run that must be made only once and on settled values
(`\write18`, `Ctx::wait_settled`) counts a node on its start as unsettled.

A quiet point moves the cursor on; it checks the nodes past it only where it has
nothing left to let go, or nothing has committed since the last one.

**Why every committed result still rests on reads that hold.** The engine's
invariant is: a clean node that no wake is due for has only reads that hold.
Here it is: *a clean node not on its start* has. (a) On its start, a commit
skips the start's reads in its own check. (b) Off it, the node is asked again
after `on_start` is cleared, and that run asks them all; the reads carry no
change count, so the unchanged-field shortcut never vouches for them. (c) No
evaluation ends, no loop-back value is published and no output is written
while a node is on its start: each quiet point checks them all first
(`start::check_all`), and none comes while the cursor moves, whose worker
holds a count of the outstanding nodes. Between (b)'s two steps the node counts
as unsettled (`Node::start_checked`).

**Races.** The commit sets `committing`, then reads `on_start`; the check clears
`on_start`, then reads `committing` (both `SeqCst`). So either the commit sees
the node off its start and checks every read itself, or the check sees it
committing (or done) and marks it to run again. A run at work when it is
checked is told (`Node::stale`): its next tick looks at its reads. Two workers
never take one node off its start: it is done under the node's start lock.
Both of these were wrong at first (the cursor moved after its run's count was
given up, so a quiet point's check ran beside it, and one of the two took back
the other's `start_checked`): a wrong start stood near the end of the text, in
4 loops of 20 of `a_wrong_start_is_always_caught` (mc 103967).

**Termination.** A start is used once an evaluation. A run on one that panics or
is stuck is run again on the line. After the last check the engine is
today's, with its own argument for ending.

**The page loop.** Where starts are given it folds on its guess of a routine's
give-back and does not wait for it: the text rests on no routine then. The
guess is read as the give-back it says, so the finisher's commit asks the loop
again only where it gives back something else.

**Mergeless.** No lock beyond a node's and a list's; no thread of its own; no
commit order. What advances in text order is the cursor.

## 4. Results (2026-12-26, `d0b56045a`)

Starts are on only where a client gives them (`PHITEX_STARTS_IN`, a measure).

**Clean builds on the starts of a finished build**, each a new process, the
packages' kept loads on disk in every column; medians of the whole build's wall,
s (accl 58727, acclnode13, n=7, 188 PDFs, each the plain -j1's byte for byte).
"Own -j1" is the same build on the same file at one thread.

| document | own -j1 | starts -j8 | starts -j16 | -j8 of own -j1 | refuted at -j8, before and now |
|---|---|---|---|---|---|
| Grail | 7.073 | 3.484 | 3.561 | 0.49 | 259, 16 |
| acm | 1.177 | 0.718 | 0.700 | 0.61 | 64, 11 |
| amsldoc | 1.237 | 0.627 | 0.599 | 0.51 | about 120, 6 |
| para4000 | 1.721 | 0.576 | 0.507 | 0.33 | 422, 0 |

The bar was 0.5 of the own -j1 for Grail and acm at -j8, and -j16 faster than
-j8 wherever work is left. Grail meets the first, acm does not. At -j16 acm,
amsldoc and para4000 are 3, 4 and 12% faster, Grail 2% slower.

What bounds acm at -j8 (one traced build of 58727, 777 ms of wall): from the first
run's begin to the last one's end 486 ms, and so about 290 outside all runs (what
that is was not looked into); inside, one run of the preamble, 180, and the link,
79, alone at work. Those three make 0.47 of the own -j1. The rest is the pages,
each finisher on the one before. Grail, 3158 ms of runs: one run of its preamble,
1574, and 1171 ms with one run at work.

**Why right starts were refuted**, each fixed where the start or the check was
made: values holding ids of the process that made them (lines' owners,
`pages:used`, a sealed line's head, now by content, `Values::name`); a
read made at another node, which the start did not say; a finisher's whole read
log taken for its reads; a check made before the text above was final, now asked
again once it is (`start::ask_again`); a file's `\input` held up by environment
reads made at a start; and an export that lacked what a run read through a
replayed load.

**With no start** (accl 58726, acclnode13, against dev `47c1622c9`, alternating,
n=11, 264 PDFs identical), at -j1: acm -0.5%, amsldoc +0.3%, Grail +0.2%,
para4000 +0.7%; at -j8 and -j16 none slower by more than 0.7%. Edits of amsldoc
(accl 58728, n=32), ms, base then new: a letter 7.7 6.3, a line broken again 18.0
16.5, a label 66.3 68.0.

**Defects found by looping whole builds.** Each but the first has a test that
fails without its fix (`bench/par106/mutant-relocate.sh`); the first has the
loops of `tests/start.rs`. All but the first are in code `dev` had too.

- A node put back on its start was unflagged after its lock, not under it, and a
  wrong start stood (`da2332b57`).
- A contributor moved from just after the node a range begins at did not ask the
  range's reader (`0576604d1`).
- `Ranges::sweep` asked twice whether a reader lives and could drop it from one of
  its two orders only: changes missed the field's readers from then on
  (`bb79fd49b`).
- A walk that stopped at a node not committed yet went on from where the node was
  moved to (`45eb08bf0`, `4006bba15`, `ab259c57b`): "Float(s) lost", Grail at
  -j8, 1 build in 300.
- A relation's input was searched for on no one layout of the line
  (`49ca0b881`): the segment the index named split before it was looked into.
  Appendix A.3 was numbered A.2, Grail at -j16, 1 build in 200, exit 0, every
  read holding.
- A walk forward lost a relation that a rebalance moved behind it (`e2603efdb`),
  and one whose own segment had split came into the new ones at their start and
  stopped at a definition before its own (`c726942a1`): a counter one step behind.
- What a commit took back of its contributions was asked for from where the node
  was moved to meanwhile (`8ed5092cb`, `4fd45c39f`).
- The place a moved node had left was looked up once for a long pass of walks, and
  by a neighbour that might have moved too (`d0b56045a`).

`PHITEX_END_CHECK=1` asks every read, and now every relation, again at the end of
a build on starts.

**Loops on the final code**, on starts, the end check on (accl 58725, mc 104471):
Grail 4000 builds at -j16; amsldoc, acm and para4000 600 each at -j8 and at -j16:
none failed, no PDF wrong. acm 6000 more at -j16: one failed.

**Three failures left open here**, acm at -j16 on starts only: "Float(s) lost",
exit 1, every read holding (1 build in about 6000); "no page fires on the real
nodes" (1 in 2900 traced); and a `gdefs` fold that no longer held, the PDF right (1
in 8327 traced). §6 says what is known of each since.

And in dev with no starts: Grail at -j16 on `e99a3eee9`, one build that made no
PDF, "the pages' writers ran before every page had finished" (accl 58438).

## 5. Starts from the last build (round 3)

`PHITEX_STARTS=1`: `phitex build` and `phitex watch` save, beside the document's
graph and after it, what each node began from, and a clean build of the document
with no graph to load takes them. **Off by default** (§6 has the numbers).

**Not in a live session.** An edit of the preamble in `watch`, or on the graph an
earlier process saved, finds the old values already: amsldoc 0.07-0.14 s for a
`\newcommand` or a package, 0.7-0.9 s for a length, against 1.0 s for a clean
build on starts. Nothing was built for it.

**Which start is whose.** Starts are kept by node id. A new build gives its nodes
the ids of the same nodes of the build that left them, found by laying the two
sequences of names side by side (`names.rs`); by argument, a line more above a
text moved its offset and nothing after it was found. 97% of nodes find a start
after each edit measured.

**A start put right.** A start says who defined each field. Where that node now
makes something else, and is final, the start is corrected in that field and the
node runs again at once (`start::correct`), at most 8 times. A node whose wake a
start answered is asked again once the node that changed is final (`Doubts`).

**The file** (`crates/engines/tex/src/starts.rs`): names, values, final
values, ids, and each node's start, decoded one node at a time as asked; a hash
over each of its two parts, any byte wrong refuses it (a build on one thread reads
the first alone, the final values, ids and symbols). It is read and indexed on its own thread
while the format loads.

**One naming.** What names a value inside another does so by content in every
build (`Values::name`): -j1 instructions against dev +0.03% amsldoc, -0.19%
para4000 (mc 104746).

**Times** (accl 58992, acclnode10, dev `cb5b83b8d`, n=5, seconds; every PDF
identical). dev is a clean build; the others are on the starts of the unedited
text.

| | dev -j1 | dev -j8 | starts -j1 | starts -j8 | starts -j16 | -j8 over own -j1 |
|---|---|---|---|---|---|---|
| amsldoc | 1.562 | 1.809 | 1.385 | 1.002 | 1.041 | 0.72 (bar 0.55) |
| acm | 1.648 | 1.602 | 1.300 | 0.928 | 1.110 | 0.71 (bar 0.65) |
| Grail | 7.143 | 6.051 | 7.563 | 4.252 | 4.515 | 0.56 (bar 0.55; 0.65 in accl 58957) |

Of the gain of -j8 over own -j1, kept after an edit (bar 80%):

| | command | length | package | paragraph | section moved |
|---|---|---|---|---|---|
| amsldoc | 101% | 103% | 96% | 97% | 71% |
| acm | 105% | 108% | 107% | 98% | 140% |
| Grail | 75% | 94% | 25% | 91% | 27% |

After a package more or a section moved Grail is slower on starts at -j8 than with
none (6.8 and 7.0 s, dev 6.3 and 6.1): its long pictures run again one after
another, each on a name the one before leaves (`\pgf@layerboxsaved@background`,
microtype's font list). At -j1 starts cost Grail 6%.

What holds the others: the start of the build is one worker's. acm's class, a kept
load, is applied in 0.2 s (23 305 reads, 17 725 definitions); amsldoc's node 17 runs
0.19 s, its load not kept; the links and the files at the end take 0.1 s.

**Saving** takes 109 ms (amsldoc, 7% of a clean build), 91 (acm, 5.5%), 283
(Grail, 4%), after the PDF, the command's return and the graph; 10.5, 9.9 and
24.0 MB.

**Defects of this round's own code**, found by looping its tests under load:

- A node kept for the front was marked gone when the front came to it, not when it
  was let go; still running then, it stood for ever and the build never ended
  (1 loop in 20 of `a_run_lost_on_a_wrong_start_is_taken_off_it` at -j2, 0 of
  3000 since).
- With every worker on a guess that goes round, none was idle to tell them; a long
  run does it now (`start::beside`).
- A node in doubt was queued twice and verified by two workers at once.
- A run asked again for a range read it had kept, of the field it parked on, was
  taken for one woken by the answer it parked on; its kept reads went unchecked and
  a moved one stood in its record (acm with a section moved, 33 builds in 200 at
  -j16, the PDF right in each). The code is dev's; without starts it did not happen
  in 800 builds. `Node::kept_moved`; 0 in 1000 since.

**Loops on the final code**, on starts, the end check on (mc 104949, accl 58969):
acm 3000 at -j16 and 600 at -j8; amsldoc, para4000 and Grail 600 at each; 200 at
-j16 after each of the five edits of acm, amsldoc and Grail: 10 200 builds, none
failed, no PDF wrong, every read holding.

Ordinary edits of amsldoc (accl 58971, acclnode05, n=80), ms, dev then this: a letter
8.3 8.3, a line broken again 20.5 20.7, a label 95.5 94.7.

## 6. Round 4: what a start is held up by

On `e5da37a27`, where a read of a list's names rests on the names (`Step::Names`).
A start answers such a read, and is checked in each field the read found.

**What changed.**

- The front stands at a place, not at a node: one that moves no longer takes the
  front with it (`Front::at_pos`).
- A run at work on a start is told of a definition that moved, and stops at its next
  look, at most an eighth of its run later (`correct_at_work`); one that ends is
  looked at before its commit's walk. Before, a picture of 0.7 s ran to its end
  first.
- A field its start lacks is answered by what the last definer not yet run left
  (`foresee`), and in a text moved about by the definer that now stands nearest
  before the reader (`taken_over`).
- A run that names a node not placed yet goes again once that is placed
  (`lost_until`).
- A run on its start that has been at work for 20 ms keeps its worker
  (`Ctx::yield_to_prefix`), unless it has gone on for a second.
- The values of the starts, and those a kept class load reads, are made once, on up
  to seven threads, while the format loads (`Kept::warm`).

**The lost float.** A commit keeps a placement that still stands where the run places
it, after a node and its children, and moves it otherwise. It judged that by labels
read one after the other, in segments that are not its own. With a segment relabelled
between two of them, a page's finisher that stood just before the piece its page now
ends at had a new label past that piece's old one, and was kept there with that piece
for its anchor. No read says where a node was put, so nothing asked again: every read
held, and the float that piece adds went to no page. In the lines of both failed
builds looked at (`PHITEX_END_LINE`, `b99da264b` and that with the fixes below) one
node stands before its anchor, the finisher of page 12, seven and eight places before
piece 467; in no right build does one. The judgement is of one layout now
(`read::on_one_layout`, `read::label`), as reads are since issue #5, and
`PHITEX_END_CHECK` says which nodes stand before their anchor.
`commit::tests::a_placement_is_kept_by_labels_of_one_layout` relabels between the two
looks and fails without it. The code is dev's, and nothing in it is of starts: they
only make a commit's pieces move more often.

**A node on the move**, a second defect of the same judgement. A node made and not
placed yet, or lifted by a move under way, has label 0, and every label is past 0.
One with no place is none to stand after now, and a node placed after one on the move
is placed again by that move once it is done (`OnMove`), unless its placer has put it
elsewhere since, which is looked at under the lock that lifts it:
`relocate::a_node_placed_after_one_lifted_goes_after_it_where_it_lands`,
`commit::tests::a_move_leaves_a_node_where_its_placer_has_put_it_since`. Without that
last look the float was still lost, 1 build in 10 000; that the look is what that
build lacked is read from the code and the test, not from a log of the build.

**A build that never ended**, Grail at -j16 on starts, once, in the timing runs of
this round. A start may name a definer that this build placed too and, its placer
run again, no longer has. Gone, it was taken for one still to settle; the doubt left
of it was due at once, as it was gone; and the reader was asked again, by the one
worker with anything to do, so that no quiet point ever came. A node gone defines
nothing (`certain`): `start::a_start_that_names_a_node_gone_since_is_put_right`.
`PHITEX_TIME_LIMIT_SECS` did not end that build: the limit is looked at in runs, and
none was made.

**The `gdefs` fold.** A run asked again for a range it had kept, of the field it
parked on, was taken for one woken by the answer it parked on, and what it kept went
unchecked (§5, last defect; `park::a_kept_read_of_the_field_parked_on_is_checked`).

**How often, where it happened** (acm at -j16 on starts, mc, the end check on; the
engine of §4, `38796f222`, or `b99da264b`, the same but for its reports, with the
fixes named):

| with | builds | "Float(s) lost" | stale `gdefs` fold |
|---|---|---|---|
| none (105003 and before) | 21 600 | 3 | |
| the kept read checked | 2 596 | 1 | |
| a node with no place is none to follow (105241) | 4 800 | 0 | 1 |
| both (105262) | 10 728 | 1 | 0 |
| ... and `OnMove` (105305) | 744 | 1 | 0 |
| ... and labels of one layout (105311) | 10 098 | 1, the node named | 0 |
| ... and `OnMove`'s last look (105395) | 27 573 | 0 | 0 |

So the fold goes with the kept read: 0 in 49 143 builds with it. The float goes with
the last two together; that each was a cause is shown by its test, and by the lines
of the builds that failed for the first. The rate of the sixth row would leave 0 in
27 573 to chance once in 15 times.

`53181ced6` with `0d1cbd582` had made the float rare by themselves (0 in 20 000): the
front lets a node go once, so fewer runs move their placements. They hid it.

**"No page fires on the real nodes"** was not seen again: 0 in 12 000 traced builds of
that pair, and in none of the builds above, which were not traced. A finisher standing
before its piece could make it; that it did is not known.

**Loops on the final code** (`1a45ade3d`, accl 59375), on starts, the end check on, which
now looks at where nodes stand too: acm, amsldoc, para4000 and Grail 400 at -j8 and 400
at -j16 each, and 100 at -j16 after each of the five edits of acm, amsldoc and Grail:
4 700 builds, none failed, no PDF wrong, nothing reported.

**What still holds a build up.** Grail with a section moved: its pictures use the
arrow tip `\pgf@arrow@id@count` numbers and the font `\MT@font@list` lists in the
order they first come, so with one moved each later picture reads what the one
before it leaves. That chain is the document's.

**Times** (acclnode10, base `e5da37a27`, n=5, seconds to the command's return, each
PDF the one-thread build's; amsldoc and acm accl 59307 on `27701d479`, Grail accl
59357 on `1a45ade3d`). "Off" is this engine with no starts, "on" with those of the
unedited text.

| | base -j1 | off -j1 | on -j1 | base -j8 | off -j8 | on -j8 | off -j16 | on -j16 | on: -j8 of own -j1 |
|---|---|---|---|---|---|---|---|---|---|
| amsldoc | 1.369 | 1.380 | 1.103 | 1.640 | 1.618 | 0.505 | 1.913 | 0.564 | 0.46 (bar 0.55) |
| ... a command | 1.376 | 1.385 | 1.095 | 1.595 | 1.546 | 0.566 | 2.016 | 0.592 | |
| ... a length | 1.373 | 1.396 | 1.101 | 1.562 | 1.627 | 0.521 | 1.801 | 0.690 | |
| ... a package | 1.367 | 1.388 | 1.101 | 1.566 | 1.587 | 0.601 | 1.860 | 0.617 | |
| ... a paragraph | 1.369 | 1.389 | 1.102 | 1.515 | 1.609 | 0.583 | 2.004 | 0.574 | |
| ... a section moved | 1.376 | 1.390 | 1.134 | 1.564 | 1.533 | 0.690 | 2.009 | 0.734 | |
| acm | 1.460 | 1.472 | 1.023 | 1.480 | 1.437 | 0.579 | 1.300 | 0.670 | 0.57 (bar 0.65) |
| ... a command | 1.458 | 1.478 | 1.018 | 1.403 | 1.440 | 0.601 | 1.335 | 0.788 | |
| ... a length | 1.465 | 1.474 | 1.019 | 1.491 | 1.417 | 0.647 | 1.451 | 0.647 | |
| ... a package | 1.468 | 1.472 | 1.030 | 1.451 | 1.541 | 0.786 | 1.301 | 0.731 | |
| ... a paragraph | 1.455 | 1.465 | 1.028 | 1.347 | 1.465 | 0.595 | 1.282 | 0.721 | |
| ... a section moved | 1.462 | 1.470 | 1.267 | 1.415 | 1.458 | 0.752 | 1.256 | 0.763 | |
| Grail | 6.355 | 6.452 | 6.585 | 4.823 | 4.941 | 2.842 | 5.133 | 2.807 | 0.43 (bar 0.55) |
| ... a command | 6.358 | 6.430 | 6.555 | 4.801 | 5.114 | 2.795 | 5.963 | 2.914 | |
| ... a length | 6.350 | 6.438 | 6.577 | 5.105 | 4.855 | 2.847 | 5.187 | 3.074 | |
| ... a package | 6.339 | 6.433 | 6.572 | 5.241 | 5.156 | 3.841 | 5.449 | 4.123 | |
| ... a paragraph | 6.594 | 6.697 | 6.782 | 4.954 | 5.084 | 2.998 | 6.013 | 3.031 | |
| ... a section moved | 6.839 | 6.926 | 6.896 | 4.910 | 5.016 | 5.292 | 6.596 | 5.459 | |

Of what -j8 saves over off -j8 on the unedited text, kept after an edit (bar 80%):
amsldoc 88, 99, 89, 92, 76%; acm 98, 90, 88, 101, 82%; Grail 110, 96, 63, 99%, and
none with a section moved, which is 6% slower at -j8 on starts than off.

At -j1 starts cost Grail 2%, not its reading them (a build on one thread reads the
file's first part alone: no change), nor the first runs' records kept to save them
(none kept: no change); the evaluation itself is that much longer, the runs as many.
Off, this engine runs 0.16% (amsldoc), -0.03% (para4000) and 0.31% (acm) more
instructions at -j1 than the base (callgrind, accl 59374); its times are 0.8 to 1.5%
longer.

Ordinary edits of amsldoc (accl 59475, acclnode05, n=120), ms, base then this: a
letter 8.6 8.5, a line broken again 20.8 21.3; two more sessions of nearly this code
beside them 9.3 to 9.4 and 23.2 to 23.5, so a session's place in the row weighs more
than any difference between the two.

