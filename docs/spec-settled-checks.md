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

**Clean builds on the starts of a finished build**, each a new process, the
packages' kept loads on disk in every column; medians of the whole build's wall,
s (accl 58418, acclnode13, n=7, 188 PDFs, each the plain -j1's byte for byte).
"Own -j1" is the same build on the same file at one thread.

| document | plain -j1 | plain -j8 | plain -j16 | own -j1 | starts -j8 | starts -j16 | -j8 of own -j1 |
|---|---|---|---|---|---|---|---|
| amsldoc | 1.416 | 1.571 | 1.689 | 1.235 | 0.620 | 0.589 | 0.50 |
| acm | 1.914 | 1.393 | 1.538 | 1.176 | 0.710 | 0.713 | 0.60 |
| para4000 | 1.614 | 0.619 | 0.598 | 1.719 | 0.572 | 0.511 | 0.33 |
| Grail | 10.376 | 8.212 | 8.160 | 7.149 | 3.481 | 3.578 | 0.49 |

The bar was 0.5 of the own -j1 for Grail and acm at -j8, and -j16 faster than
-j8 wherever work is left. Grail meets the first, acm does not. At -j16 amsldoc
and para4000 are faster, acm is the same and Grail 3% slower.

**Refuted starts at -j8**, one traced build of each: Grail 259 before, 17 now;
amsldoc about 120, 9; acm 64, 14; para4000 422, 0. The causes, each fixed where
the start or the check was made: values holding ids of the process that made
them (lines' owners, `pages:used`, a sealed line's head, now by content,
`Values::name_across`); a read made at another node, which the start did not
say; a finisher's whole read log taken for its reads; a check made before the
text above was final, now asked again once it is (`start::ask_again`); a file's
`\input` held up by environment reads made at a start; and an export that lacked
what a run read through a replayed load.

**With no start** (accl 58417, acclnode13, against dev `551aa3f15`, alternating,
n=9, 216 PDFs identical), s, base then new, at -j1: acm 1.903 1.896, amsldoc
1.411 1.423, Grail 10.298 10.281, para4000 1.613 1.616: none slower by more than
0.9%. At -j8 and -j16 none by more than 1.8%. Edits of amsldoc (accl 58409, n=32),
ms: a letter 7.5 7.3, a line broken again 18.2 17.3, a label 88.9 87.3.

**What bounds acm.** On an earlier commit (accl 58063) one run of its preamble
took 621 ms, the link 77, the last page's finisher 50 and the process itself
about 85. What is left past those is the page loop's chain of finishers.

**Defects found by looping whole builds**, each fixed at its root with a test
that fails without the fix (`bench/par106/mutant-relocate.sh`), but the first,
which has the loops of `tests/start.rs`. The last five are in code `dev` has too:

- a node put back on its start was unflagged after its lock, not under it, and a
  wrong start stood (`da2332b57`);
- a contributor moved from just after the node a range begins at did not ask the
  range's reader (`0576604d1`);
- `Ranges::sweep` asked twice whether a reader lives and could drop it from one of
  its two orders only: changes missed the field's readers from then on
  (`bb79fd49b`);
- a walk that stopped at a node not committed yet went on from where the node was
  moved to, not from where it had stopped (`45eb08bf0`, `4006bba15`,
  `ab259c57b`): LaTeX's "Float(s) lost", Grail at -j8, 1 build in 300;
- a relation's input was searched for on no one layout of the line
  (`rel_value_at`): the segment the index named split before it was looked into,
  and the search went on past the definition. A counter was stepped from an
  earlier section's value: appendix A.3 numbered A.2, Grail at -j16, 1 build in
  200, exit 0, every read holding.

`PHITEX_END_CHECK=1` asks every read, and now every relation, again at the end of
a build on starts. The relations were added for the last of these: no read showed
it.

**Not fixed here.** A forward walk (`reask_from`) notes no layout either: a
rebalance that moves a relation from the next segment into the one the walk has
just left would hide it. Found by reading, never seen in a build.

@@LOOPS@@

