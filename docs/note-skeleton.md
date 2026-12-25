# The skeleton interpreter, measured (2026-12-25)

Part A of docs/spec-skeleton.md, on branch `par106-skel`. Observe-only: it runs
after a finished build and is compared with what the kept runs read. It feeds
nothing to the engine and is compiled out without the feature `skel`.

**The bar is not met.** Time is 33-41% of the kept text's (bar: 20%). Kept run
time in pieces with every start-state read right is 80% / 87% / 65% on amsldoc /
acm / Grail (bar: 90%). Counting only the reads whose definer is text, it is
92.5% / 94.0% / 74.8%.

## What it is

One run over the whole body from `\begin{document}`, in text order, on one
state: no load, publication or continuation a piece. Where a piece of the build
begins, the state there is its prediction. Pictures are left out (an empty box);
everything else is run, line breaking included.

The shortcuts tried first (characters, formulas, macros learnt to leave
nothing) are kept as modes and are not worth having. amsldoc, one job each:

| `PHITEX_SKEL_MODE` | time | text-defined reads right | job |
|---|---|---|---|
| `boxes` (shortcuts on) | 213.5 ms | 71.4% | 57791 |
| `run` (pictures only) | 204.1 ms | 85.5% | 57798 |

The saving is in continuity, not in skipping: the same pieces run one by one,
faithfully, take 510 ms against 207 ms.

## Numbers (accl job 57838, acclnode10, -j1, medians of 7 repetitions in one process)

| | amsldoc | acm sample-sigconf | Grail |
|---|---|---|---|
| skeleton | 206.6 ms | 224.7 | 791.6 |
| share of the build's kept text runs | 32.6% | 40.2% | 40.8% |
| share of the same pieces rerun one by one | 40.5% | 60.0% | 72.3% |
| times the slice's share of the body (19.7 / 26.8 / 7.2%) | 1.7 | 1.5 | 5.7 |
| pieces whose beginning was not seen | 1 of 1003 | 1 of 520 | 14 of 1002 |
| **every read right**, share of time | **79.5%** | **87.2%** | **65.4%** |
| reads defined by text right | 92.5% | 94.0% | 74.8% |
| ... first-use fonts and counter symbols excused too | 93.6% | 96.1% | 85.8% |

The slice's share comes from another, traced build: that row is approximate.
"Counter symbols" are values the build holds as a symbol of the piece that set a
counter; they are excused only where the symbol's digits equal the skeleton's.

By kind of piece, share of time with every read right / text-defined ones right:

| | with its own text (`exec`) | a rest after a cut (`resume`) |
|---|---|---|
| amsldoc | 87.4 / 97.6% | 71.8 / 89.7% (51% of the time) |
| acm | 89.1 / 99.1% | 84.6 / 91.8% (41%) |
| Grail | 76.7 / 79.7% | 43.3 / 76.7% (34%) |

Grail with its pictures run too (57821): 3863 ms, 76.1% / 84.9%, 92.1% with the
excuses. Its pictures load fonts and change the math size for the text after.

## What is still wrong

- **Page values**: `\count0`, `\deadcycles`, the page's start (`pages:start:*`),
  `\@freelist` after floats. 13 points on amsldoc, 9 on Grail. Only a guess for
  float lists is built, none for the page number.
- **Grail, pictures left out**: first-use fonts, `\glb@currsize` and the box of
  `\strut` size with it (3%), the current math font (4%).
- **Grail, counters**: `\@currentlabel` as a symbol (about 7 points).
- **Not understood**: `\@currentHref` and `\XKV@tempa` in Grail's rests inside
  floats, `\count153` in one amsldoc table, 14 pieces of Grail not seen begin.
- **Time**: Grail's is mostly `\ac` (expl3 expansion) and boxes. No memo of
  repeated calls was built.

## How far to trust it

- The three documents were also the ones it was tuned on. No other was tried.
- `\vsize` inside a group is taken from the group: a rule made for amsldoc's
  `multicols` index, worth 7 points there.
- It is given more than a clean build has: the settled preamble, the values read
  back from the final `.aux`, and the places where the build cut its pieces.
- A read of nothing defined counts as equal to 0, no glue or an empty list; a
  continuation's own field and reads made at another place are not compared.
- The hit rate is a model of what a build would gain. No build ran faster.

## With it compiled out

Clean builds at -j1, this branch and 0226d23e8 interleaved, medians of 7, PDFs
equal: acm 2.463 -> 2.484 s (+0.9%), Grail 11.77 -> 11.99 (+1.9%) (57829);
amsldoc 1.671 -> 1.671 (57836). 57829 had amsldoc 1.933 -> 1.675; it did not
repeat in 57836 nor with the same source on both sides (57835), and its cause is
not known: not a gain. Format, clippy with and without `skel`, and the tests of
`phitex-tex` and `phitex-defuse` pass (57837). Not run: the other crates' tests,
wasm, the corpus, -j8 and -j16, edits.

## The engine hook

None is built. What feeding needs from `phitex-defuse`:

1. A prediction for a piece not run yet, a field and a value, put where
   `Operation::predicted_defs` puts its own, from a worker that is not running
   the piece's definer.
2. A key for rests: they do not exist before the piece before them is cut. The
   skeleton can keep its state at each place a cut is allowed, looked up by the
   place in the input when the rest is made.
3. The check against settled values (part B), and in it a counter's symbol equal
   to its digits, and first-use fonts as relations.
4. Restarting the skeleton from settled values that differ from its own.

The harness already changes `phitex-defuse` more than a hook would: `skel.rs`
(new), the feature `skel`, a test at the top of `reaching_at` (read.rs), and
guards in ctx.rs (`wait_for_routine`, `wait_for_settling`, `hold_at_frontier`,
`recheck`, `claim`, `claim_rest`, `resumed`, `depth`, `hole_before`). All are
constant false without the feature. They will meet par106-settle's changes.

## Next

Feed the `exec` pieces only, on one worker, once part B's check stands: they are
the half to two thirds of the time where the text-defined reads are 98-99% right
on two documents, and they need no cut places. That measures a build instead of
a model. Then the page number and page start, then the time (the skeleton split
along the text, as docs/note-hindsight-slices.md finds).

To repeat: `bench/par106/skel.sh` (report), `ab.sh` (cost when off), `check.sh`.
