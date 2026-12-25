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

## 4. Results (2026-12-25)

Starts are on only where a client gives them (`PHITEX_STARTS_IN`, a measure).
Nothing makes them on a first build yet.

**Clean builds on the starts, claims, node ids and loop-back values of a
finished build**, each a new process; medians of the whole build's wall, s.
"Own -j1" is the same build on the same file at one thread, which uses only
its loop-back values (one pass fewer): the fairer base.

| document (accl 57921, n=7) | plain -j1 | plain -j8 | own -j1 | starts -j8 | of plain -j1 | of own -j1 | starts -j16 |
|---|---|---|---|---|---|---|---|
| amsldoc | 1.518 | 1.740 | 1.329 | 0.718 | 0.47 | 0.54 | 0.683 |
| acm | 2.312 | 1.885 | 1.596 | 1.153 | 0.50 | 0.72 | 1.208 |
| para4000 | 1.610 | 0.614 | 1.724 | 0.614 | 0.38 | 0.36 | 0.536 |
| Grail | 11.722 | 9.493 | 8.492 | 6.539 | 0.56 | 0.77 | 6.314 |

All 176 PDFs are the plain -j1's, byte for byte. (On mc, 104002, n=5, before the
last fix: amsldoc 0.43 and 0.49, acm 0.50 and 0.74, para4000 0.34 and 0.32.)
So the bar of 0.5 is met by amsldoc against a plain -j1 and missed against its
own; by acm only just, and only against a plain -j1; not by Grail.

**What is left on the critical path** (57827's logs). acm: one run of the
preamble, 607 of 1009 ms. Grail: the same, 1.31 of 6.2 s, then pictures, two of
the longest run twice, and 3.0 s with one worker at work. amsldoc: two runs of
about 100 ms and the page layer's chain. The starts are not all right: about
120 of amsldoc's 1235, 65 of acm's 573, 420 of para4000's 5380 and 262 of
Grail's 1185 are refuted at -j8. A perfect predictor would have none, and why
these are is not known.

**With no start** (accl 57924, against `bfcca171a`, alternating, n=5, 120 PDFs
all identical), s, base then new: amsldoc -j1 1.519 1.521, -j8 1.745 1.689,
-j16 1.797 1.796; acm 2.314 2.329, 1.870 1.834, 1.967 1.976; para4000 1.595
1.622, 0.631 0.623, 0.594 0.594; Grail 11.620 11.741, 9.394 9.547, 9.415 9.411.
None apart by more than 2%, each pair's ranges overlapping; -j1 is the slower by
0.1 to 1.7% in all four. Edits of amsldoc at -j8 (accl 57925, n=32), ms: a
letter 10.5 9.9, a line broken again 24.8 24.1, a label 110.3 106.3.

**Found on the way, on `dev` too.** A run that waits for the committed frontier
(`Ctx::wait_settled`: `\write18`, a tool's node) was given passes at the
frontier while a long run past it was the only one at work, stopped there
again and took the next: 66 001 tries in 200 ms at -j2 on `bfcca171a`
(`settled::a_run_waiting_for_the_committed_frontier_is_not_let_go_with_a_pass`,
mc 103999). Past 1 048 576 tries the build fails. Fixed here
(`Node::held_settled`).

**Defects of the starts found by looping whole builds**, each fixed at its root
(the defuse tests alone met only the first two):

- a wrong start stood near the text's end (§3, Races);
- a run going round on its start, begun as the front came to it, was never
  told (`start::begin`): 2 loops of `tests/start.rs` in 60;
- the page loop's guess was made again after every miss, and rests and
  finishers woke each other up to 338 times each: now until a node's guess was
  wrong once (`Ctx::may_guess`);
- the check's queue entry could be taken as a run and the wake's go with a
  park, and the node stayed unsettled for good: Grail at -j16 hung, 4 builds in
  50 (accl 57862). A run that begins now has no check due (`sched::work`), and a
  debug build asserts at each quiet point that no node is left so.

Looped on the final code, no build failed and no PDF was wrong: Grail at -j16
120 builds (accl 57919), amsldoc, acm and para4000 at -j16 200 each (mc 104014).
Not looped on it: -j8. The defuse suite: release 3 times (mc 104015), `start`,
`settled` and `settle` in a debug build 8 times (mc 104013).
