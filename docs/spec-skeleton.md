# The skeleton: a clean build's start states computed ahead (2026-12-25)

Status: a design, being built in three parts that can each be disproved alone.
Goal (the user, 2026-12-25): more cores make clean builds and edits faster,
as near linear as the document allows.

## 1. Why the earlier work did not scale

LaTeX text is a chain only because a piece must know its start state. With
every start state known, the oracle (branch `hindsight`,
docs/note-hindsight.md there) puts the kept work at:

| document | kept work | -j8, true definers waited for | -j8, start states known |
|---|---|---|---|
| amsldoc | 907 ms | 808 | 149 |
| acm | 1246 | 1163 | 712 (preamble 636) |
| Grail | 7515 | 7315 | 1597 |
| cover | 3405 | 3344 | 1854 (preamble 1115) |

These are the oracle's numbers, not a build's. Two things kept us from them:

1. **No source of right start states on a clean build.** The last committed
   value, the previous piece's and the commonest were tried: 0-4% of the waste
   recovered (docs/scaling-2026-11.md §8).
2. **The engine reruns a right guess.** With the right values seeded (branch
   `seeded-r2`), confirmed predictions went from 4 700 to 20 400 and the build
   got slower: a reader is re-asked by every intermediate commit that differs
   from what it read, though the final value would have agreed.

Waiting rules, locality and resuming from checkpoints were measured too and do
not move the wall. They are not to be tried again without a new reason.

## 2. The design

**A. The skeleton.** A second, cheap way to run a piece: it computes only the
state the piece leaves (registers, macros, \everypar, conditionals, counters,
list and heading state, \parshape, the last item's kind) and skips what cannot
change it or is unlikely to: line breaking, glyph lists, math layout, shipping,
picture bodies, and spans whose effects end with their group. It runs in text
order ahead of the full runs and gives each cut a predicted start state.
**It may be wrong.** Nothing it computes is ever output; it only predicts.
So every shortcut is allowed, and its worth is time against hit rate.

**B. Checked once, against settled values.** A run made on a prediction keeps
it. It is compared when the definer it stands for is *settled* (will not commit
again in this pass), not at each intermediate commit. Settledness spreads as
data flows, node by node: a node is settled when it has committed, every read
of its last run is confirmed by a settled definer, and nothing unsettled before
it may define what it read. No global lock, no merge thread, no serial commit.
Only a wrong final value reruns a reader.

**C. The preamble.** Package loads are predicted from machine-wide records
(`pkgrec.rs`) so loads and the body overlap; a first build of a new document
with known packages has them. With no record, the skeleton covers what it can.

Exactness is unchanged: a committed result always rests on reads that hold.

## 3. Bars

| part | go on if | stop and report if |
|---|---|---|
| A | skeleton time <= 20% of the kept text's, and >= 90% of kept text run time is in pieces with every start-state read right (amsldoc, acm, Grail) | either is out of reach after its largest causes are fixed |
| B | with perfect predictions, amsldoc -j8 <= 0.5x its -j1 (page layer included) | the remaining time is shown to be elsewhere, with the critical path |
| C | with records, body text starts before the last load commits; acm's preamble <= 0.5x | as above |

Always: PDFs byte-identical at -j1/-j8/-j16; -j1 no more than 3% slower; edits
no slower at any -j. Timings on one accl node, base and new interleaved, local
disk, medians of at least 5.
