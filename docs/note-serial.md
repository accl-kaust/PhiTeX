# What a clean build does while no node runs

`bench/par106/serial.sh` (a profile build) puts a clean build's phases, its
nodes' runs and the engine's own work between them on one clock, from before
the process starts till its caller has its exit status, and `serial.py` adds
them up to the wall time. Milliseconds, medians of 3, the loads' records kept
(a second build of the class); before [58768, acclnode12], after [58801,
acclnode13]:

| -j8 | acm | amsldoc | Grail | para4000 |
|---|---|---|---|---|
| outside runs, before | 202 | 250 | 701 | 227 |
| outside runs, after | 129 | 192 | 530 | 102 |
| process start to `main` | 19 → 5 | 21 → 5 | 21 → 5 | 58 → 5 |
| settings, engine, TeX Live there | 14 → 4 | 15 → 4 | 14 → 5 | 52 → 10 |
| format found, read, loaded, graph made | 13 → 10 | 13 → 10 | 41 → 36 | 8 → 5 |
| units cut and analysed | 9 → 12 | 20 → 19 | 14 → 17 | 13 → 12 |
| nodes pushed, the loads' predictions | 63 → 15 | 16 → 9 | 113 → 32 | 11 → 9 |
| commits alone | 45 → 48 | 115 → 118 | 229 → 245 | 34 |
| sweep alone, others waiting | 10 → 2 | 24 → 2 | 51 → 1 | 1 |

What went: the front process of `phitex build` found out what its worker finds
out again; the values a kept load defines were made one after another in the
push; the sweep of old readers held every worker; the inputs were searched for
again at the end; unused PDF commands were dropped on the wall. Of the time in
runs, the link's tail makes its fonts' programs on the build's threads, and a
build that ends keeps no states of the writer (acm's link 80 → 56 ms).

What stays is mostly **commits alone**: the engine puts in one run's results
and nothing else can run yet. They are many and short (amsldoc at -j8: about
120 ms in commits mostly under 1 ms) and no part of them stands out. By part
[58802], ms of amsldoc's: under the segment's lock 20, waking the readers 26,
merging the reads kept from the last run 20, the placements 11, coding the
reads 10, planning them 7, the commit's own check 7. A commit is not split
among threads: a tenth of a millisecond is what waking a thread costs.

On start states given from a file (`PHITEX_STARTS_IN`,
docs/spec-settled-checks.md §1) the time outside runs of acm at -j8 is 200 ms,
of which about 103 is the reading of that file, 107 of amsldoc's 220, 107 of
para4000's 177, 245 of Grail's 710 [58823]: what the measure costs, not what
a build does.
