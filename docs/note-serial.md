# What a clean build does while no node runs

`bench/par106/serial.sh` (a profile build) puts a clean build's phases, its
nodes' runs and the engine's own work between them on one clock, from before
the process starts till its caller has its exit status, and `serial.py` adds
them up to the wall time. Milliseconds, medians of 3, the loads' records kept
(a second build of the class), dev at 4172e1b30 against par106-serial, both on
acclnode03 [58909, 58910]; the newer nodes 12 and 13 take about 0.65 of these
times:

| outside runs, before → after | -j1 | -j8 | -j16 |
|---|---|---|---|
| acm | 557 → 498 | 285 → 165 | 284 → 153 |
| amsldoc | 647 → 593 | 374 → 281 | 408 → 293 |
| Grail | 1384 → 1296 | 1168 → 838 | 1359 → 874 |
| para4000 | 853 → 685 | 349 → 169 | 364 → 187 |

| at -j8, before → after | acm | amsldoc | Grail | para4000 |
|---|---|---|---|---|
| process start to `main` | 33 → 9 | 34 → 9 | 34 → 10 | 75 → 9 |
| the main file's head, the engine, TeX Live there | 23 → 7 | 23 → 6 | 23 → 6 | 64 → 15 |
| the format loaded, the graph made | 10 → 13 | 10 → 13 | 19 → 22 | 5 → 5 |
| units cut and analysed | 13 → 18 | 30 → 32 | 21 → 22 | 20 → 19 |
| nodes pushed, the loads' predictions | 85 → 12 | 19 → 10 | 145 → 31 | 13 → 11 |
| the layout warnings' labels | 1 → 1 | – | 24 → 1 | 55 → 6 |
| the inputs listed as it ends | 12 → 0 | 7 → 0 | 12 → 0 | 0 |
| commits alone | 60 → 54 | 173 → 170 | 444 → 344 | 74 → 64 |
| nobody at work, or one sweeping | 17 → 19 | 45 → 10 | 123 → 53 | 8 → 7 |

What went: the front process of `phitex build` found out what its worker finds
out again; the values a kept load defines were made one after another in the
push; the sweep of old readers held every worker; the inputs were searched for
again at the end; unused PDF commands were dropped on the wall. Of the time in
runs, the link's tail makes its fonts' programs on the build's threads, and a
build that ends keeps no states of the writer (acm's link 80 → 56 ms on nodes 12 and 13 [58768, 58801]).

What stays is mostly **commits alone**: the engine puts in one run's results
and nothing else can run yet. They are many and short (amsldoc at -j8:
most under 1 ms) and no part of them stands out. By part, on
acclnode13 [58802], ms of amsldoc's 118: under the segment's lock 20, waking the readers 26,
merging the reads kept from the last run 20, the placements 11, coding the
reads 10, planning them 7, the commit's own check 7. A commit is not split
among threads: a tenth of a millisecond is what waking a thread costs.

On start states given from a file (`PHITEX_STARTS_IN`,
docs/spec-settled-checks.md §1) the time outside runs of acm at -j8 is 200 ms,
of which about 103 is the reading of that file, 107 of amsldoc's 220, 107 of
para4000's 177, 245 of Grail's 710 [58823]: what the measure costs, not what
a build does.
