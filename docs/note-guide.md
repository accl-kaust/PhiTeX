# First builds with the guide (2026-12-26)

Branch `par106-guide`: the skeleton as a guide (docs/note-skeleton-feed.md) on
the finished settled checks (docs/spec-settled-checks.md). On by default since
2026-12-28 (`PHITEX_GUIDE=0`: not; docs/note-first-build.md); measured here with
`PHITEX_GUIDE=1`; at one thread and for a text with no `\begin{document}`
(para4000) there is none.

**amsldoc gains a quarter; acm does not change; Grail loses 13%.**

## Walls, s (accl 58824, acclnode12, medians of 9, interleaved)

`dev` 4172e1b30; `off` this branch; `guide` with it. Each build in a fresh
folder, no graph and no starts kept; the packages' loads kept, in all three. All
324 PDFs are equal over the three and -j1, -j8, -j16.

| | dev | off | guide | guide / dev |
|---|---|---|---|---|
| amsldoc -j1 | 1.432 | 1.440 | 1.446 | |
| amsldoc -j8 | 1.560 | 1.560 | 1.142 | 0.73 |
| amsldoc -j16 | 1.640 | 1.685 | 1.167 | 0.71 |
| acm -j1 | 1.937 | 1.940 | 1.943 | |
| acm -j8 | 1.426 | 1.433 | 1.461 | 1.02 |
| acm -j16 | 1.500 | 1.496 | 1.476 | 0.98 |
| Grail -j1 | 10.498 | 10.506 | 10.522 | |
| Grail -j8 | 8.049 | 8.304 | 9.108 | 1.13 |
| Grail -j16 | 8.198 | 8.202 | 9.263 | 1.13 |
| para4000 -j1 | 1.641 | 1.658 | 1.654 | |
| para4000 -j8 | 0.617 | 0.621 | 0.631 | 1.02 |
| para4000 -j16 | 0.598 | 0.605 | 0.614 | 1.03 |

Before any change here (58759, n=7): amsldoc 1.431, acm 1.535, Grail 9.306 at
-j8, against dev's 1.557, 1.411, 8.213.

## What was changed, by what it gave

1. **The text waits for its guide.** 908 of amsldoc's nodes had run before the
   guide came, and again after; 387 of acm's, 432 of Grail's. A node the guide has
   yet to come to is now kept, dirty and uncounted, until the guide has told it
   its start, has left its piece or has ended, or the front comes to it. amsldoc
   -j8 1.389 -> 1.121 (58772). `PHITEX_GUIDE_WAIT=0`: no.
2. **No start behind the front.** A rest placed in the second pass was given what
   the guide had said of the first. Only a quiet point would check it, and each
   long run after it waited for that. Grail about 9.3 -> 8.9 (58798; two jobs).
3. **`\expandafter\xdef\csname a\endcsname{\csname b\endcsname}`** read the old
   meaning of `a`, which it overwrites: one look-up could be put off, and the second
   made the first. Each TikZ picture ran again for it. In dev too, and faster there with no guide (`par106-csname`,
   58836, n=9): Grail -j1 10.281 -> 10.070, -j8 8.215 -> 7.771, the others the same.
4. A run on its start gives its worker to no node before it.

Tried and dropped, at -j8: a field a skipped picture defined read from the line
from then on (Grail 11.06, before 9.3); the same for what page routines define (no
change); `PHITEX_CLEAN_HOLDS` (Grail 10.3-11.0, acm 1.56-1.66); no starts for
pictures (no change); starts for the document's own pieces alone (Grail 8.59
against 8.87, amsldoc 1.194 against 1.111); the text held near its front
(`ahead.rs`, for nodes with no start: Grail 9.59 against 9.12).

## Shape at -j8 (58834, one traced build of three, ms)

| | amsldoc | acm | Grail |
|---|---|---|---|
| end, guide off, on | 1452, 1056 | 1276, 1283 | 8010, 8588 |
| the guide begins, takes | 133, 243 | 187, 354 | 412, 955 |
| the first quiet point, off, on | 1012, 599 | 619, 637 | 3806, 1996 |
| starts used, confirmed, refuted | 1101, 801, 44 | 409, 336, 23 | 683, 531, 70 |
| run time on starts that stood to the end | 449 | 178 | 780 |
| on starts, thrown or run again | 447 | 266 | 3593 |
| with no start | 2184 | 3168 | 18600 |
| thrown / busy at -j1, on | 2.08 | 1.72 | 1.62 |

(A run on a right start that a later pass runs again counts as thrown.)

## What bounds acm and Grail

**The later passes.** With a finished build's loop-back values given
(`PHITEX_STARTS_FINALS`, 58783, n=5, -j8; dev in the same job):

| | dev | guide | guide, true loop-backs | no guide, true loop-backs |
|---|---|---|---|---|
| acm | 1.407 | 1.436 | 1.095 (0.78) | 1.153 (0.82) |
| amsldoc | 1.495 | 1.118 | 0.962 (0.64) | 1.262 (0.84) |
| Grail | 8.05 | 10.83 | 9.34 | 6.202 (0.77) |

(Grail's guide here had the field rule since dropped, and not change 2.) So
neither reaches 0.75 even with every reference right from the start.

**acm: the guide is no faster than the text.** 142 of its 341 ms are the title,
80 the end with the bibliography, 65 `\begin{document}` (58781), which the front
runs at the same time. The first pass ends no sooner.

**Grail: pictures one after another.** The first four, 714, 560, 816 and 647 ms,
each ask whether a font or an arrow tip was used before, and the one before is
the first to use it; the guide leaves pictures out. Then the second pass turns the
answers again, no citation printing a bold `?` any more, and three more runs of 0.6
to 1.0 s follow. docs/spec-first-use.md has a design for the first half; made so
that a picture always does its own first-use work, it would answer both. Not
built.

## Correct

Clean builds with the guide, every read and relation asked again at the end, each
PDF against a -j1 build's: 400 each of amsldoc, acm and
Grail at -j8 and at -j16, 0 bad (58825, 58826, 58830, 58831; code 0dec70c8e).
para4000 as often, 0 bad, with no guide and so no such check.
