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

A node may have a **start** (`Start`): field to value, as it reaches the node.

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
A node taken off its start while it runs is told, and its commit checks all
its reads.

**Runs that make nothing.** A run on a start that panics, is stuck or meets a
node its start names that is not on the line yet (`Ctx::there`) is dropped and
kept until the cursor reaches it; so is a node said to be claimed. Neither is
an outstanding node meanwhile; a quiet point lets go what is left.

**What settled means here.** The cursor passes a node when everything before it
has *committed*, not when everything before it has been *confirmed*. That is
weaker than the brief's rule and is so on purpose: with right starts the two
are the same, with a wrong one the nodes after it are asked again by its
commit, as today, and the corrections run side by side where a strict rule
would do them one after another. A run that must be made only once and on
settled values (`\write18`, `Ctx::wait_settled`) counts a node on its start as
unsettled.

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
