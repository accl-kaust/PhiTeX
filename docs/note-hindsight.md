# The hindsight oracle (2026-11-15, agent hindsight, branch `hindsight`)

The question (user): "Do the build with hindsight tracking, and see what we
could have done ahead of time." Where would speculation pay, before we build
more of it?

## 1. The tool

- `PHITEX_HINDSIGHT=<file>` (observe builds only; compiled out otherwise):
  at the end of each evaluation, every live node's last committed run: its
  reads in kind, field, path, the offset in the run at which it was first
  made, the digest of the value seen (`Values::digest`, equal across
  builds), the true definer (the definition reaching it now) and the
  definers back while the answer stays the same; its definitions (offset,
  value digest, the digest through every path anyone reads the field by)
  and contributions; and the evaluation's history of commits (`H` lines:
  node, run time, the cause and its field and site, whether the products
  equal the last record's, split into state / contributions / output, and
  the contributed fields that moved).
- `bench/hindsight/run.sh` (acclnode11, local disk): today's -j1/-j8
  times (release, 3 each after a warm build), the dump of a -j1 build and
  of a copy with one word edited (the "previous build"), and a -j8
  refutation log (`PHITEX_REFUTE_LOG`, observe+profile).
- `bench/hindsight/hindsight.py`: the oracle; `tables.py`: these tables.
  Results: `phitex-runs/n11-hindsight/` (dumps gzipped, text, json).
- Found on the way, fixed on this branch: `PHITEX_REFUTE_LOG` deadlocked
  every -j8 build of acmart's sample and of Grail (2 of 2 each, all threads
  in futex waits): `note_refute` locked the reader's record, which
  `guard::of_record` holds while it calls the walk that calls it. It now
  takes the lock only if free ("?" otherwise; 0/3 hangs after).

The model. The kept work is each node's last run (the final pass, its
loop-back reads of aux values taken as known). A read waits for its true
definer's commit; a picture child waits for its figure to reach the read
of its output (the figure's overlay is its state at the picture). Times are
the observe build's run times, measured.
- atomic: a run starts once all its definers have committed.
- resume: a run starts at once and stops at each read whose definer has not
  committed.
- -jinf is the exact longest path; -j8/-j16 a list schedule (earliest
  unbounded start first). Edges in cycles (finishers' `fold:pitems` over
  items of the piece after them) are dropped, so the bounds are optimistic
  by that much.
- Guessers per blocking read: pre (the value at `\begin{document}`'s
  commit), prev (the value the last node of the same operation left), warm
  (the reader's own value in the previous build), mode (the commonest value
  read so far, known at 0: optimistic), today (the last committed
  definition: right from the first commit of a definer with that answer),
  done (first-use guards: the reader waits only if it defines the field).
- Speculation: a wrong guess reruns the reader from the read once the
  true value is known; its readers wait for the rerun unless it is
  harmless, drawn at the field's rate of -j8 refutations whose rerun gave
  equal products ("cutoff").

## 2. Results

Today's times are release on acclnode11 (median of 3); every other number
is from the oracle (ms).

| doc | today -j1 | today -j8 | kept work | preamble commits | atomic -j8 / -j16 / -jinf | resume -j8 / -j16 / -jinf |
|---|---|---|---|---|---|---|
| amsldoc | 1.73 s | 2.03 s | 907 ms | 200 ms | 839 / 839 / 839 | 808 / 808 / 806 |
| para4000 | 1.70 s | 0.66 s | 1169 ms | - | 349 / 303 / 297 | 344 / 297 / 292 |
| acm | 2.52 s | 2.19 s | 1246 ms | 636 ms | 1204 / 1204 / 1206 | 1163 / 1163 / 1165 |
| cover | 5.81 s | 5.71 s | 3405 ms | 1115 ms | 3360 / 3359 / 3359 | 3344 / 3344 / 3344 |
| grail | 12.16 s | 11.46 s | 7515 ms | 1902 ms | 7373 / 7373 / 7414 | 7315 / 7315 / 7316 |

Guessers, every right guess of one guesser taken (resume, ms, -j8 / -jinf):

| doc | none | pre | prev | warm | mode | today | done | speculate cold | speculate warm |
|---|---|---|---|---|---|---|---|---|---|
| amsldoc | 808 / 806 | 770 / 767 | 805 / 417 | 149 / 103 | 572 / 570 | 735 / 703 | 808 / 806 | 789 / 613 | 149 / 103 |
| para4000 | 344 / 292 | 344 / 292 | 344 / 184 | 180 / 104 | 344 / 291 | 344 / 291 | 344 / 292 | 344 / 275 | 180 / 104 |
| acm | 1163 / 1165 | 1139 / 1140 | 1157 / 926 | 712 / 712 | 1030 / 998 | 1112 / 1118 | 1154 / 1165 | 1148 / 1086 | 712 / 712 |
| cover | 3344 / 3344 | 3331 / 3331 | 3331 / 2734 | 1854 / 1850 | 3215 / 3215 | 3204 / 3204 | 3340 / 3340 | 3280 / 2824 | 1854 / 1850 |
| grail | 7315 / 7316 | 7081 / 7079 | 7286 / 6244 | 1597 / 1597 | 6657 / 6638 | 6912 / 6613 | 7313 / 7316 | 7183 / 6776 | 1597 / 1597 |

### amsldoc

Critical path (resume, -jinf): 635 links. By key (ms after waiting on it / links): `vlist:last` 211/165, `cont:169:0` 73/1, `cs:reserved@c` 61/29, `cont:1146:0` 43/1, `cs:par` 34/63, `cs:if@nobreak` 30/26, `pages:end` 29/1, `fold:gdefs` 19/18, `cs:reserved@a` 14/40, `cs:if@nmbrlist` 14/4.

By class known at the start: other 75.1 ms, paragraph start state 52.0 ms, continuation 22.2 ms, page number/state 5.7 ms, first use 1.4 ms, citation 0.0 ms, ref/pageref 0.0 ms.

| key | reads | stalls | known at start saves | best guesser | hit | saves |
|---|---|---|---|---|---|---|
| `vlist:last` | 1574 | 182 | 12.8 ms | warm; cold: mode 873/1571 10.5 ms | 1574/1574 | 12.8 ms |
| `cs:reserved@c` | 562 | 54 | 8.9 ms | warm; cold: prev 542/561 6.0 ms | 562/562 | 8.9 ms |
| `cs:par` | 876 | 272 | 4.6 ms | warm; cold: prev 863/876 3.7 ms | 876/876 | 4.6 ms |
| `cs:if@endpe` | 29 | 24 | 3.0 ms | warm; cold: mode 21/28 3.0 ms | 29/29 | 3.0 ms |
| `cs:reserved@a` | 277 | 51 | 1.4 ms | warm; cold: today 277/277 1.4 ms | 277/277 | 1.4 ms |
| `cs:@currentlabelname` | 76 | 9 | 0.1 ms | warm; cold: today 76/76 0.0 ms | 76/76 | 0.1 ms |
| `cs:if@inlabel` | 199 | 27 | 0.0 ms | warm; cold: mode 168/199 0.0 ms | 199/199 | 0.0 ms |
| `skind` | 191 | 64 | 0.0 ms | warm; cold: today 191/191 0.0 ms | 191/191 | 0.0 ms |
| `cs:if@nmbrlist` | 58 | 26 | 0.0 ms | warm; cold: today 58/58 0.0 ms | 58/58 | 0.0 ms |
| `pages:end` | 7 | 7 | 0.0 ms | warm; cold: mode 6/6 0.0 ms | 7/7 | 0.0 ms |

Rules (-j8 / -j16 / -jinf ms; wrong guesses, harmless):

- paragraph start state <- previous piece: 809 / 809 / 791; wrong 1244, harmless 511
- paragraph start state <- commonest so far: 780 / 780 / 777; wrong 1650, harmless 697
- first-use guards taken as run: 808 / 808 / 806; wrong 51, harmless 0
- page numbers <- previous piece: 808 / 808 / 806; wrong 119, harmless 6
- everything <- preamble's end: 770 / 769 / 766; wrong 19611, harmless 6316
- everything <- previous piece: 805 / 805 / 511; wrong 3169, harmless 829
- everything <- warm (own last build): 149 / 104 / 103; wrong 289, harmless 147
- everything <- commonest so far: 572 / 572 / 561; wrong 6986, harmless 1683

Rounds: first runs 976 ms, reruns 295 ms. By the class of the field that moved:

| class | roots (equal) | reruns | ms | by layer: runs, ms, cut off |
|---|---|---|---|---|
| other | 852 (769) | 1001 | 100 | finish 26, 47, 0 (state 0, profile 1); pages 961, 30, 879 (state 879, profile 961); resume 9, 15, 3 (state 3, profile 4); exec 3, 8, 0 (state 0, profile 1); files 2, 0, 2 (state 2, profile 2) |
| written file | 2 (0) | 86 | 82 | exec 3, 45, 0 (state 0, profile 1); finish 9, 18, 4 (state 4, profile 4); resume 3, 12, 0 (state 0, profile 0); files 4, 5, 3 (state 3, profile 4); pages 64, 2, 8 (state 8, profile 64); toolnode 1, 1, 1 (state 1, profile 1); readback 2, 0, 1 (state 2, profile 2) |
| ref/pageref | 9 (0) | 75 | 55 | finish 10, 19, 0 (state 0, profile 0); resume 14, 17, 9 (state 9, profile 9); exec 8, 17, 1 (state 1, profile 3); pages 43, 2, 32 (state 32, profile 43) |
| citation | 12 (0) | 46 | 35 | exec 12, 22, 0 (state 0, profile 0); finish 6, 11, 0 (state 0, profile 0); pages 26, 1, 19 (state 19, profile 26); resume 2, 0, 2 (state 2, profile 2) |
| page number/state | 63 (55) | 80 | 24 | finish 7, 13, 2 (state 2, profile 3); exec 3, 7, 0 (state 2, profile 0); pages 69, 2, 64 (state 64, profile 69); resume 1, 1, 0 (state 0, profile 0) |

Refuted reads at -j8 by class (reruns with equal products): other 4363 (31%), paragraph start state 3319 (46%), page number/state 323 (25%), continuation 321 (53%), first use 173 (18%), citation 29 (0%), ref/pageref 28 (0%), written file 6 (0%).

### para4000

Critical path (resume, -jinf): 1393 links. By key (ms after waiting on it / links): `param:hsize` 40/1, `pages:page:4809:4809:0` 33/1, `pages:end` 32/1, `<start>` 1/0, `vlist:last` 1/5, `pages:page:6840:6840:678` 1/1, `pages:page:4815:4815:3` 1/1, `pages:page:5523:5523:239` 1/1, `pages:page:6867:6867:687` 0/1, `pages:page:6750:6750:648` 0/1.

By class known at the start: page number/state 186.6 ms, paragraph start state 1.7 ms, other 0.0 ms, continuation 0.0 ms.

| key | reads | stalls | known at start saves | best guesser | hit | saves |
|---|---|---|---|---|---|---|
| `vlist:last` | 4000 | 3600 | 1.0 ms | warm; cold: mode 3999/3999 1.0 ms | 4000/4000 | 1.0 ms |
| `param:hsize` | 5093 | 801 | 0.8 ms | prev | 5092/5092 | 0.8 ms |
| `pages:page:6867:6867:687` | 1 | 1 | 0.3 ms | warm; cold: prev 0/1 0.0 ms | 1/1 | 0.3 ms |
| `pages:page:6876:6876:690` | 1 | 1 | 0.2 ms | warm; cold: prev 0/1 0.0 ms | 1/1 | 0.2 ms |
| `pages:page:6873:6873:689` | 1 | 1 | 0.1 ms | warm; cold: prev 0/1 0.0 ms | 1/1 | 0.1 ms |
| `pages:page:6864:6864:686` | 1 | 1 | 0.1 ms | warm; cold: prev 0/1 0.0 ms | 1/1 | 0.1 ms |
| `pages:page:6861:6861:685` | 1 | 1 | 0.1 ms | warm; cold: prev 0/1 0.0 ms | 1/1 | 0.1 ms |
| `pages:page:6870:6870:688` | 1 | 1 | 0.1 ms | warm; cold: prev 0/1 0.0 ms | 1/1 | 0.1 ms |
| `pages:page:6879:6879:691` | 1 | 1 | 0.1 ms | warm; cold: prev 0/1 0.0 ms | 1/1 | 0.1 ms |
| `pages:end` | 3 | 3 | 0.1 ms | warm; cold: mode 2/2 0.1 ms | 3/3 | 0.1 ms |

Rules (-j8 / -j16 / -jinf ms; wrong guesses, harmless):

- paragraph start state <- previous piece: 344 / 297 / 292; wrong 0, harmless 0
- paragraph start state <- commonest so far: 344 / 298 / 291; wrong 0, harmless 0
- first-use guards taken as run: 344 / 297 / 292; wrong 0, harmless 0
- page numbers <- previous piece: 344 / 297 / 277; wrong 1381, harmless 0
- everything <- preamble's end: 344 / 297 / 292; wrong 0, harmless 0
- everything <- previous piece: 344 / 297 / 276; wrong 2072, harmless 0
- everything <- warm (own last build): 180 / 110 / 104; wrong 788, harmless 0
- everything <- commonest so far: 344 / 297 / 291; wrong 1382, harmless 0

Rounds: first runs 1152 ms, reruns 102 ms. By the class of the field that moved:

| class | roots (equal) | reruns | ms | by layer: runs, ms, cut off |
|---|---|---|---|---|
| other | 4804 (4111) | 5497 | 91 | pages 5497, 91, 4804 (state 4804, profile 5497) |
| page number/state | 692 (692) | 692 | 11 | pages 692, 11, 692 (state 692, profile 692) |

Refuted reads at -j8 by class (reruns with equal products): paragraph start state 5 (0%).

### acm

Critical path (resume, -jinf): 327 links. By key (ms after waiting on it / links): `<start>` 618/0, `vlist:last` 174/124, `pages:end` 84/1, `pages:page:537:537:18` 43/1, `<child>` 34/1, `cs:reserved@a` 31/4, `cont:362:0` 29/1, `cs:reserved@c` 18/52, `cs:l__hook_return_tl` 18/1, `cs:if@nobreak` 13/9.

By class known at the start: paragraph start state 48.2 ms, other 15.3 ms, page number/state 8.5 ms, continuation 3.1 ms, citation 0.0 ms, first use 0.0 ms, ref/pageref 0.0 ms.

| key | reads | stalls | known at start saves | best guesser | hit | saves |
|---|---|---|---|---|---|---|
| `vlist:last` | 503 | 128 | 26.6 ms | warm; cold: mode 372/500 24.5 ms | 503/503 | 26.6 ms |
| `cs:reserved@c` | 247 | 74 | 1.8 ms | warm; cold: today 247/247 1.8 ms | 247/247 | 1.8 ms |
| `cs:if@nobreak` | 239 | 29 | 0.1 ms | warm; cold: mode 206/239 0.0 ms | 239/239 | 0.1 ms |
| `cs:if@noskipsec` | 90 | 32 | 0.1 ms | warm; cold: mode 83/89 0.1 ms | 90/90 | 0.1 ms |
| `pages:end` | 6 | 6 | 0.0 ms | warm; cold: mode 5/5 0.0 ms | 6/6 | 0.0 ms |
| `param:everypar` | 85 | 17 | 0.0 ms | warm; cold: mode 84/85 0.0 ms | 85/85 | 0.0 ms |
| `skind` | 132 | 9 | 0.0 ms | warm; cold: today 132/132 0.0 ms | 132/132 | 0.0 ms |
| `pdf:pagekeys` | 6 | 6 | 0.0 ms | today | 6/6 | 0.0 ms |
| `param:endlinechar` | 369 | 228 | 0.0 ms | pre | 369/369 | 0.0 ms |
| `cs:subsection` | 11 | 8 | 0.0 ms | pre | 10/10 | 0.0 ms |

Rules (-j8 / -j16 / -jinf ms; wrong guesses, harmless):

- paragraph start state <- previous piece: 1159 / 1159 / 1148; wrong 224, harmless 52
- paragraph start state <- commonest so far: 1124 / 1124 / 1123; wrong 921, harmless 173
- first-use guards taken as run: 1154 / 1154 / 1165; wrong 799, harmless 80
- page numbers <- previous piece: 1163 / 1163 / 1165; wrong 38, harmless 0
- everything <- preamble's end: 1139 / 1139 / 1140; wrong 27993, harmless 2276
- everything <- previous piece: 1157 / 1157 / 971; wrong 571, harmless 89
- everything <- warm (own last build): 712 / 712 / 712; wrong 103, harmless 12
- everything <- commonest so far: 1030 / 1030 / 998; wrong 9031, harmless 595

Rounds: first runs 1421 ms, reruns 761 ms. By the class of the field that moved:

| class | roots (equal) | reruns | ms | by layer: runs, ms, cut off |
|---|---|---|---|---|
| written file | 1 (0) | 226 | 309 | exec 86, 131, 1 (state 21, profile 1); resume 9, 92, 3 (state 4, profile 5); finish 14, 77, 2 (state 2, profile 9); pages 113, 6, 101 (state 101, profile 113); files 2, 4, 1 (state 1, profile 2); readback 2, 0, 1 (state 1, profile 2) |
| other | 398 (375) | 531 | 196 | resume 37, 108, 23 (state 23, profile 28); exec 5, 36, 2 (state 2, profile 2); finish 12, 33, 0 (state 0, profile 6); pages 476, 19, 439 (state 439, profile 476); files 1, 0, 1 (state 1, profile 1) |
| paragraph start state | 4 (0) | 16 | 175 | finish 3, 131, 1 (state 1, profile 1); resume 3, 41, 0 (state 1, profile 0); exec 2, 2, 0 (state 1, profile 0); files 3, 0, 2 (state 2, profile 3); pages 5, 0, 4 (state 4, profile 5) |
| ref/pageref | 3 (0) | 48 | 62 | resume 10, 36, 5 (state 5, profile 9); exec 7, 21, 1 (state 1, profile 4); finish 6, 4, 0 (state 0, profile 6); pages 25, 1, 18 (state 18, profile 25) |
| page number/state | 24 (19) | 29 | 19 | finish 2, 13, 0 (state 0, profile 2); exec 2, 6, 0 (state 1, profile 0); pages 25, 1, 22 (state 22, profile 25) |

Refuted reads at -j8 by class (reruns with equal products): other 6263 (17%), paragraph start state 2772 (23%), first use 811 (11%), continuation 277 (46%), citation 120 (0%), ref/pageref 95 (34%), page number/state 59 (17%), written file 3 (0%).

Could start after the preamble (>= 1 ms, at most 8 reads of values defined after it): resume 1 nodes 6 ms.

### cover

Critical path (resume, -jinf): 213 links. By key (ms after waiting on it / links): `cs:@currenvir` 1498/1, `cs:reserved@c` 868/44, `cs:reserved@a` 434/30, `cont:187:0` 100/1, `<child>` 63/1, `cont:594:0` 46/1, `pages:end` 43/1, `cs:usetikzlibrary` 40/1, `<start>` 26/0, `skind` 20/1.

By class known at the start: other 631.3 ms, continuation 30.0 ms, first use 10.3 ms, paragraph start state 3.8 ms, page number/state 2.7 ms, ref/pageref 0.0 ms.

| key | reads | stalls | known at start saves | best guesser | hit | saves |
|---|---|---|---|---|---|---|
| `cs:reserved@c` | 155 | 45 | 49.9 ms | warm; cold: today 155/155 49.9 ms | 155/155 | 49.9 ms |
| `cs:reserved@a` | 126 | 36 | 14.0 ms | warm; cold: today 126/126 14.0 ms | 126/126 | 14.0 ms |
| `skind` | 20 | 8 | 2.0 ms | warm; cold: prev 18/20 2.0 ms | 20/20 | 2.0 ms |
| `cont:629:0` | 1 | 1 | 0.5 ms | warm; cold: prev 1/1 0.0 ms | 1/1 | 0.5 ms |
| `cont:628:0` | 1 | 1 | 0.5 ms | warm; cold: prev 1/1 0.0 ms | 1/1 | 0.5 ms |
| `cont:625:0` | 1 | 1 | 0.5 ms | warm; cold: prev 1/1 0.0 ms | 1/1 | 0.5 ms |
| `pages:page:627:627:29` | 1 | 1 | 0.0 ms | warm; cold: pre 0/1 0.0 ms | 1/1 | 0.0 ms |
| `pages:end` | 7 | 7 | 0.0 ms | warm; cold: mode 6/6 0.0 ms | 7/7 | 0.0 ms |
| `cat:123` | 161 | 147 | 0.0 ms | prev | 161/161 | 0.0 ms |
| `pdf:pagekeys` | 12 | 12 | 0.0 ms | warm; cold: today 12/12 0.0 ms | 12/12 | 0.0 ms |

Rules (-j8 / -j16 / -jinf ms; wrong guesses, harmless):

- paragraph start state <- previous piece: 3344 / 3344 / 3341; wrong 58, harmless 6
- paragraph start state <- commonest so far: 3343 / 3343 / 3343; wrong 115, harmless 38
- first-use guards taken as run: 3340 / 3340 / 3340; wrong 67237, harmless 344
- page numbers <- previous piece: 3344 / 3344 / 3344; wrong 46, harmless 0
- everything <- preamble's end: 3331 / 3331 / 3326; wrong 50261, harmless 455
- everything <- previous piece: 3331 / 3331 / 2815; wrong 772, harmless 46
- everything <- warm (own last build): 1854 / 1850 / 1850; wrong 1, harmless 0
- everything <- commonest so far: 3215 / 3215 / 3215; wrong 29507, harmless 467

Rounds: first runs 3634 ms, reruns 2167 ms. By the class of the field that moved:

| class | roots (equal) | reruns | ms | by layer: runs, ms, cut off |
|---|---|---|---|---|
| written file | 2 (0) | 27 | 1654 | exec 1, 1498, 0 (state 0, profile 0); resume 6, 100, 1 (state 1, profile 1); finish 14, 56, 4 (state 4, profile 5); pages 5, 0, 3 (state 3, profile 5); files 1, 0, 1 (state 1, profile 1) |
| other | 159 (119) | 198 | 512 | exec 2, 405, 0 (state 0, profile 1); resume 16, 90, 0 (state 0, profile 1); pages 178, 9, 148 (state 148, profile 178); finish 1, 8, 0 (state 0, profile 0); files 1, 0, 1 (state 1, profile 1) |
| page number/state | 30 (29) | 31 | 1 | pages 31, 1, 30 (state 30, profile 31) |

Refuted reads at -j8 by class (reruns with equal products): other 3075 (14%), first use 1092 (0%), paragraph start state 579 (58%), continuation 288 (16%), page number/state 18 (67%), written file 2 (0%).

Could start after the preamble (>= 1 ms, at most 8 reads of values defined after it): pdfpage 1 nodes 3 ms.

### grail

Critical path (resume, -jinf): 563 links. By key (ms after waiting on it / links): `cs:g_file_curr_name_str` 1366/1, `pic:4e39538529f9a5ec:0` 874/1, `pic:ac9f6ae2bebb8faa:0` 700/1, `pic:405825080069a082:0` 681/1, `pic:ee262e3d82422ba3:0` 671/1, `vlist:last` 652/186, `pic:377460e25a35cd61:0` 503/1, `cs:reserved@c` 310/98, `pages:end` 185/1, `pic:b80e392036c0a46d:0` 165/1.

By class known at the start: other 619.6 ms, picture start state 132.6 ms, paragraph start state 67.6 ms, first use 17.5 ms, continuation 14.9 ms, page number/state 8.9 ms, citation 0.0 ms, ref/pageref 0.0 ms.

| key | reads | stalls | known at start saves | best guesser | hit | saves |
|---|---|---|---|---|---|---|
| `cs:reserved@c` | 439 | 114 | 65.4 ms | warm; cold: mode 382/438 56.6 ms | 439/439 | 65.4 ms |
| `vlist:last` | 627 | 214 | 46.3 ms | warm; cold: today 627/627 43.9 ms | 627/627 | 46.3 ms |
| `cs:reserved@a` | 341 | 29 | 20.9 ms | warm; cold: today 341/341 20.9 ms | 341/341 | 20.9 ms |
| `cs:if@nobreak` | 493 | 54 | 1.9 ms | warm; cold: mode 402/493 1.2 ms | 493/493 | 1.9 ms |
| `cs:if@noskipsec` | 218 | 48 | 0.4 ms | warm; cold: mode 191/217 0.4 ms | 218/218 | 0.4 ms |
| `cs:@currentlabelname` | 115 | 40 | 0.2 ms | warm; cold: today 115/115 0.0 ms | 115/115 | 0.2 ms |
| `cs:par` | 453 | 105 | 0.1 ms | prev | 453/453 | 0.1 ms |
| `cs:usepackage` | 13 | 11 | 0.0 ms | prev | 12/12 | 0.0 ms |
| `pages:end` | 7 | 7 | 0.0 ms | warm; cold: mode 6/6 0.0 ms | 7/7 | 0.0 ms |
| `param:endlinechar` | 828 | 420 | 0.0 ms | pre | 828/828 | 0.0 ms |

Rules (-j8 / -j16 / -jinf ms; wrong guesses, harmless):

- paragraph start state <- previous piece: 7315 / 7315 / 7281; wrong 523, harmless 84
- paragraph start state <- commonest so far: 7265 / 7265 / 7266; wrong 1408, harmless 318
- first-use guards taken as run: 7313 / 7313 / 7299; wrong 1107, harmless 139
- page numbers <- previous piece: 7315 / 7315 / 7316; wrong 103, harmless 2
- everything <- preamble's end: 7081 / 7081 / 6910; wrong 243164, harmless 7213
- everything <- previous piece: 7286 / 7286 / 6282; wrong 2839, harmless 429
- everything <- warm (own last build): 1597 / 1597 / 1597; wrong 268, harmless 122
- everything <- commonest so far: 6657 / 6639 / 6401; wrong 19842, harmless 1521

Rounds: first runs 7570 ms, reruns 4224 ms. By the class of the field that moved:

| class | roots (equal) | reruns | ms | by layer: runs, ms, cut off |
|---|---|---|---|---|
| other | 808 (702) | 1878 | 4012 | pic 3, 2236, 1 (state 3, profile 3); exec 214, 672, 8 (state 74, profile 9); resume 93, 567, 54 (state 54, profile 71); finish 112, 457, 0 (state 0, profile 61); pages 1444, 52, 1164 (state 1164, profile 1444); files 10, 27, 5 (state 5, profile 10); readback 2, 0, 2 (state 2, profile 2) |
| paragraph start state | 22 (4) | 53 | 178 | resume 16, 83, 4 (state 6, profile 12); finish 3, 77, 0 (state 0, profile 0); exec 9, 16, 0 (state 1, profile 1); pages 25, 1, 23 (state 23, profile 25) |
| page number/state | 60 (56) | 68 | 34 | finish 2, 19, 0 (state 0, profile 1); exec 2, 13, 0 (state 0, profile 0); pages 64, 2, 60 (state 60, profile 64) |

Refuted reads at -j8 by class (reruns with equal products): other 11591 (10%), paragraph start state 2386 (36%), first use 651 (17%), citation 499 (13%), continuation 325 (67%), page number/state 254 (11%), ref/pageref 70 (13%), written file 4 (50%).

Could start after the preamble (>= 1 ms, at most 8 reads of values defined after it): resume 2 nodes 16 ms.



Speculating every blocking read (best cold guesser per field, else
prev/pre/today; -jinf, with cutoff / no cutoff / every wrong guess
harmless): amsldoc 613 / 614 / 586; para4000 276 / 276 / 276; acm 1086 /
1106 / 1018; cover 2824 / 2824 / 2422; Grail 6776 / 6821 / 4474. With the
previous build's values first (warm): amsldoc 103, para4000 104, acm 712,
cover 1850, Grail 1597.

## 3. What the numbers say

1. **With perfect def-use and no guessing, nothing gets faster.** The kept
   work is a chain: resume-mode -jinf is 89% of the kept work on amsldoc,
   93% on acm, 98% on the cover, 97% on Grail. Only para4000 (plain, one
   page chain) has room (292 of 1169 ms, the page→page state). -j8 equals
   -jinf on all but para4000 (344 vs 292): more cores are worthless
   until reads are guessed.
2. **The chain is spread over many fields; no single key unlocks it.**
   Known at the start, the best single key saves 13 ms (amsldoc
   `vlist:last`), 65 ms (Grail `\reserved@c`); a whole class at most 75 ms
   (amsldoc), 620 ms (Grail "other"), 187 ms (para4000 page state). The
   critical path's links: `vlist:last` (the last item of the main list,
   read by every paragraph start), LaTeX's scratch macros `\reserved@a/c`
   (read across a cut by `\@ifnextchar`), `\par`, `\if@nobreak`, the
   continuations `cont:*`, and on Grail the eight pictures (3.8 s, each
   waiting for its figure: the figure reaches it, waits for it, goes on),
   the class load (1.37 s on `g_file_curr_name_str`) and the preamble
   (commits at 1.9 s).
3. **Cold guessers recover little; the last build's values recover most.**
   Every right guess of one cold guesser at once (-jinf): prev is best on
   amsldoc (806 → 417, 1.9x), para4000 (292 → 184), the cover (3344 →
   2734); mode on acm (1165 → 998) and Grail (7316 → 6638, 1.1x). Warm
   (the reader's own value in the previous build) is right on 100% of the
   matched reads and gives amsldoc 103 ms (7.8x), para4000 104 (2.8x),
   acm 712 (1.6x: the preamble, 636 ms, stays), cover 1850 (1.8x: the
   cover picture, 1.5 s, is one run), Grail 1597 (4.6x: the class load and
   the longest picture remain).
4. **Wrong guesses are mostly not harmless at the reader**, but they stop at
   the page layer. Refuted reads at -j8 whose rerun gave equal products:
   paragraph start state 23-58% (`skind` 56-89%), continuations 46-67%,
   first use 0-18%, page numbers 11-25%, citations 0-13%, refs 0-34%. In
   the -j1 cascades the reader's products move (citations: 0 of 12 exec
   reruns equal on amsldoc), but the page loop cuts off: 879 of 961
   (amsldoc), 1164 of 1444 (Grail) page-loop reruns have equal state.
   The finishers do not: 0 of 112 Grail finisher reruns came out equal,
   0 of 26 amsldoc. Counting harmless wrong guesses as wins moves the
   cold speculation only on documents with pictures (Grail 6776 → 4474 if
   every wrong guess were harmless; 6776 at the measured rates).
5. **Rounds.** At -j1 the committed reruns are 295 ms on amsldoc, 102 on
   para4000, 761 on acm, 2167 on the cover, 4224 on Grail; runs stopped
   before a commit another 455 / 0 / 903 / 2385 / 5903 ms.
   - Cover: 1.5 s of the 2.2 s is the cover picture run again because
     `course.toc`/`.out` changed: the picture and `\tableofcontents` are
     one piece. A cut after the picture (or the picture as a child)
     removes the whole second pass's cost.
   - Grail: 2.2 s is three picture reruns on first-use fields
     (`\MT@font@list`: products all equal; the bold font cs
     `TU/LinLibertine(0)/b/n/8` twice: state and profile equal, output
     not). Finishers rerun 112 times (457 ms), none equal.
   - amsldoc: the pass-1 finishers are re-placed and run again (finish
     reruns 26 + 10 + 6, none equal); citations and refs rerun 12 + 8
     text runs, none equal, cut off at the page loop.
6. **Placing work early.** With hindsight, almost nothing big can start
   right after the preamble: per document at most two nodes of 1 ms or more
   read at most 8 values defined after it (Grail: two continuations,
   16 ms). The pictures read 100-240 values from their figure's overlay
   (the figure's own settings) and their `Before(figure)` reads of the text
   (fonts, microtype's list, `\reserved@c`); 99.8% of their overlay reads
   answer "not overlaid".

## 4. Ranked speculation rules

Saved ms are -jinf of the oracle unless said; wrong-but-harmless guesses
count as wins (their readers keep the speculative products).

1. **Seed every read from the previous build's record (warm), checked at
   the commit as today.** Where: `Ctx::read` of a node that has a recorded
   read of the field in the persisted graph (`note-persisted-graph.md`),
   answered with that value and filed as a prediction. Saves amsldoc
   703 ms (7.8x of the kept chain, -j8 149 ms), para4000 188 (2.8x),
   acm 453 (1.6x), cover 1494 (1.8x), Grail 5719 (4.6x, -j8 1597).
   Wrong on 0.4-1% of the blocking reads; 12-51% of those harmless.
   Only for builds with a record (a reopened document, CI rebuilds),
   not a first build.
2. **Cut the piece after a picture or an expensive run that reads a
   loop-back file** (`\tableofcontents`, `.out`), so the second pass
   reruns only the reader. Where: the cut rule (candidates at
   `\tableofcontents`/`\listof*`/`\input` of an aux-written file). Saves
   the cover's 1.5 s second-pass rerun of its picture (≈ 1.36x on today's
   5.8 s); none elsewhere measured.
3. **First-use guards as relations (append-if-absent, spec-first-use
   §5), so a picture does not rerun when an earlier user takes the block.**
   Where: `\MT@font@list` and the font cs definitions read by pictures.
   Saves Grail's 2.2 s of picture reruns at -j1 (and their -j8 refutation
   cascades); cold speculation of "done" alone saves 0-17 ms of the kept
   chain, so its value is in the rounds, not the ideal schedule.
4. **Paragraph start state from the previous piece (prev), checked at the
   commit, with cutoff at the page loop.** Where: the text node's reads of
   `vlist:last`, `\par`, `\if@nobreak`, `skind`, `\reserved@a/c`, `cont:*`
   before its first command. All guessers right at once: amsldoc 806 →
   417 ms (1.9x); as a rule with real wrong guesses: amsldoc 806 → 511,
   Grail 7316 → 6282, cover 3344 → 2815 (-jinf). -j8 list schedules do
   not show it yet (the guess source is the previous piece's commit).
5. **Page numbers and page state from the previous page plus one** (para4000
   only): 292 → 277 ms; the page chain is para4000's whole critical path
   (187 ms known at the start).

Not worth building cold: "everything as at the preamble's end" (1-4%),
"mode" (up to 1.4x on amsldoc, optimistic), and early placement of
pictures (their figures' overlays and the text before them bind them).

## 5. Caveats

- One word edited is the mildest "previous build"; warm hit rates of 100%
  are for that edit, not for a week-old record.
- Node times are the observe build's at -j1; the release -j1 wall
  includes the hint pass, startup and the wasted runs (§3.5).
- Bounded schedules are list schedules: in a few rows -j8 is a little
  below -jinf (cycle edges dropped differently), and prev's -j8 does not
  reach its -jinf (the guess source is taken in text order).
- Harmlessness is drawn per field at its -j8 refutation rate, not known
  per read.
