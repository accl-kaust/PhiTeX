# The skeleton's predictions in a real build (2026-12-25)

Branch `par106-feed`: the skeleton (docs/note-skeleton.md) runs on one worker of
a clean build, beside the others, and gives nodes their starts
(docs/spec-settled-checks.md). On by default (`PHITEX_GUIDE=0`: not).

**It is right, and it is not faster overall.** amsldoc gains; acm and para4000 do
not change; Grail loses. It stays off.

## Walls, s (job 58145, acclnode10, medians of 9, kinds interleaved)

`base` 0226d23e8; `off` this branch, no guide; `on` with it; `pieces` starts for
the document's own pieces alone (`PHITEX_GUIDE_ONLY=pieces`).

| | base | off | on | pieces |
|---|---|---|---|---|
| amsldoc -j1 | 1.518 | 1.594 | 1.591 | 1.582 |
| amsldoc -j8 | 1.893 | 2.033 | 1.785 | 1.736 |
| amsldoc -j16 | 2.310 | 2.387 | 1.829 | 1.792 |
| acm -j1 | 2.325 | 2.411 | 2.403 | 2.400 |
| acm -j8 | 2.114 | 2.156 | 2.159 | 2.142 |
| acm -j16 | 2.177 | 2.294 | 2.370 | 2.353 |
| para4000 -j1 | 1.601 | 1.676 | 1.679 | 1.682 |
| para4000 -j8 | 0.630 | 0.652 | 0.652 | 0.649 |
| para4000 -j16 | 0.606 | 0.619 | 0.622 | 0.636 |
| Grail -j1 | 11.697 | 12.044 | 12.061 | 12.059 |
| Grail -j8 | 9.809 | 10.079 | 11.686 | 10.859 |
| Grail -j16 | 10.277 | 10.713 | 11.933 | 11.504 |

amsldoc at -j8 is still slower than at -j1. Its gain moves from job to job (2%
to 21% at -j8 on nearly the same code). At -j1 no guide runs.

The 3-5% that `off` costs at -j1 came with par106-settle's commits up to
b3b2fd094: that branch alone is as slow (jobs 58244, 58247), and dev 1de1d777b
and this branch before that merge (c4bd6ee18) are 2-4% faster (58245, 58246).
Which commit it is was not looked for.

## Correct

All 432 PDFs of that job are the base's. Loops with every read of every clean
node asked again at the end (`PHITEX_END_CHECK`): amsldoc -j8 300 builds (58149);
Grail, acm, para4000 and amsldoc -j16, 60 each (58150): none wrong, none hung.

On the way, starts showed a bug of the engine's own: a definition replaced by one
in a narrower scope was walked only as far as the new one is seen, so the readers
past the scope's end kept the old value (`Node::widened`; the test
`a_definition_made_narrower_asks_the_readers_past_its_scope`).

## Starts at -j8

| | given | confirmed | refuted | asked in vain | skeleton's time |
|---|---|---|---|---|---|
| amsldoc | 998 | 696 | 44 | 877 | 237 ms |
| acm | 327 | 274 | 20 | 533 | 293 ms |
| Grail | 638 | 492 | 74 | 1331 | 867 ms |

(Medians. "In vain": nodes at places the skeleton does not name, those before
`\begin{document}` too. A start neither confirmed nor refuted is of a node that
ran again or went.) The skeleton begins when all before the text has committed:
0.3 s, 0.64 s and 1.9 s into the build.

## What Grail's threads wait for (-j8, run log of job 58096)

- The runs do 43 s of work where -j1 takes 12 s: most of it is made again.
  Only one run is at work for 3.7 s of 12 s.
- The preamble is one node, 1.1 s with nothing beside it.
- Pictures of 0.6-1.0 s run two or three times, mostly because "is this font in
  microtype's list" (`\MT@font@list`) changes under them.
- `minted`'s command, 0.3 s alone; and the passes after the `.aux` and `.bbl`.

Starts change none of these but the pictures', and those stayed wrong or came
late. With the guide on, Grail took 10.1 s at c4bd6ee18 and 11.1 s after
par106-settle's newer starts and the places and pictures here (job 58148, 9 runs
each). `pieces` against `on` puts part of that on the places and pictures; the
rest is not isolated.

## Next, by what this shows

1. The first use of a font as a relation, so that a picture does not run again.
2. The preamble cut into nodes, and the skeleton begun before it has settled.
3. Fewer passes: what is read back from `.aux` predicted from the last build.
4. Only then more places, page values and the skeleton's own time.
