# First-use reads that do not flip

Built 2026-12-26: the reads of §9, which were most of what §4's traces show.
§2.2-§2.4 are not built; §9.3 says what they could still give.

Status: design (agent "resume", 2026-11-14), following
docs/spec-resume-moved-read.md §10. Agent "firstuse", 2026-11-14:
§2.1 built (§7); §2.2-§2.4 parked on the measurements of §4, with the
mechanism worked out in §5 and two corrections to §2.3 in §4.1. That section measured where a Grail
picture's runs at -j8 are refuted: early reads whose answer depends on
whether an *earlier* node has already used something.

Traced moves, from `PHITEX_CK_TRACE` and the watch log (Grail -j8, accl
28540, 28584; acclnode11 runs f19/f20):

| field | read at (of ~92k reads) | how often among picture moves |
|---|---|---|
| `cs:MT@font@list` | 4-21k | most often |
| `cs:pgf@@ar@<tip>@<params>` (pgf's arrow-tip cache) | 13-24k | about once a picture |
| `cs:TU/LinLibertine(0)/b/n/8` (a font control sequence) | 44k | once |
| `cs:pgf@sys@id@keylist@`, `cs:pgfpositionnodelaterpath` | 1.8-3.5k | about once |

## 1. The common shape: an idempotent block guarded by "done for K yet?"

Each case is TeX code of this form:

```
\ifx\csname X@K\endcsname\relax  (or: K is in \list)
  <block: global definitions that depend on K alone; add K to \list>
\fi
```

In TeX's true order, the first node that meets K runs the block, and
every later one skips it. The state after the guard is the same either
way: the block's global definitions are those the later node loads,
with the same values. What differs is only:

- **provenance:** who defines the values, and therefore who publishes
  them;
- **the block's side effects outside the state table:** log lines, a
  font loaded, and for pdfTeX the font's internal number.

So the reader's run splits at the guard, and every later read of the
block's products moves when the first user moves. That is the
refutation the traces show.

## 2. Per case

### 2.1 `pgf@sys@id@keylist@` (a dead read)

`\pgfsys@invalidate@currentid` (pgfsys.code.tex:727) is
`\expandafter\global\expandafter\let\csname pgf@sys@id@keylist@<ref>\endcsname\pgfutil@empty`.

- `\csname` of an undefined name makes it `\relax` (§372, a local
  `eq_define`). That is a read: is the name defined?
- `\global\let` then overwrites it at once.
- Whatever `\csname` found, the binding after `\global\let` is the same
  global one.
- The local `\relax` save entry is retained at the group's end, since
  §283 skips a level-one entry. It shows only in `\tracingrestores`.

**What the read becomes:** none. A `\csname` whose control sequence is
assigned globally by the very next command (`\let`, `\def`, `\gdef`,
`\xdef`, `\font`, `\chardef` and the like, with `\global` or
`\globaldefs>0`) records no read of it. The run defers the
`\csname`-made `\relax` and drops the deferral at the global assignment
(spec-deferred-reads.md's mechanism). Only when something else comes
next does it read and record as today.

**Exact because** the state after the assignment does not depend on
what was read. The one visible difference is `\tracingrestores>0`
("retaining" lines). The deferral keeps the read whenever
`\tracingrestores` or `\tracingassigns` is positive.

### 2.2 `MT@font@list` (microtype's set of fonts set up)

microtype's `\MT@set@all@codes` → `\MT@in@clist{\MT@font}\MT@font@list`
→ if absent: `\xdef\MT@font@list{\MT@font@list\MT@font,}` and the
font's setup (`\MT@setup@font`: global macros `\MT@<feature>@<font>`,
derived from the configuration and the font's name alone), plus
`Package microtype Info` log lines. The append is already a relation
(c76b9bcb0), and membership answers from it, but the answer still
decides the branch.

**What the read becomes:** a *first-use contribution*. A run that finds
K absent before itself (any node before it in the order may add it
later) runs the block as if first. It files the block's global
definitions and its log lines as a contribution keyed by
(`MT@font@list`, K), not as plain definitions. The engine folds these
contributions in text order:

- the first contribution for K is the definition;
- every later contributor's identical definitions are filed as reads of
  the first's (a cutoff by value);
- its log lines are dropped.

A contributor whose block made *different* definitions from the first's
is refuted and runs again on the real answer, today's path. The engine
compares them at commit, under the field's own lock.

**Exact because** the state each later reader sees is the first
contributor's (TeX's), and the log has the first's lines where TeX
wrote them. The equality check makes "the block depends on K alone" a
checked fact, not an assumption.

### 2.3 pgf's arrow-tip cache `pgf@@ar@<tip>@<params>`

pgf caches a computed tip: `\ifcsname pgf@@ar@...\endcsname` else
compute it and `\expandafter\xdef\csname pgf@@ar@...\endcsname{...}`.
This is the same shape as 2.2, keyed by the control sequence. The
mechanism is the same first-use contribution, for any `\ifcsname X`
followed by a `\gdef`/`\xdef` of X with nothing else global in the
block. The engine detects that shape generically (an existence read of
X, then a global definition of X, in one run with no global definition
in between), not by pgf's names.

### 2.4 The font control sequence and the font's identity

LaTeX's `\selectfont` → `\define@newfont` when `\csname <font>\endcsname`
is undefined: `\global\expandafter\font\csname <font>\endcsname=<name>
at <size>`, plus `\font@info`/`\@font@warning` log lines and the
shape's substitutions.

- **Where load order is visible in the output:**
  - pdfTeX writes a font's resource as `/F<n>`, where n is the internal
    font number, which is load order. pdfTeX also writes
    `\pdffontname` / `\fontname` / `\the\font`.
  - XeTeX's XDV numbers fonts by load order too. xdvipdfmx renames them
    in the order of first use in the XDV (page order), so Grail's PDF
    does not show load order. PhiTeX writes that PDF directly.
- **What the read becomes:**
  - The font control sequence's value must be the font's identity by
    its name and size (a value interned by (file, size, features)), not
    a load-order number.
  - The internal number pdfTeX would give is a *fold*: the font's rank
    among the distinct identities first loaded in text order. The
    engine already folds contributions in order, so this is a prefix
    count of first loads, computed where it is read: at a `/F<n>` name
    in the writer and at `\fontname`.
  - The guard (`\ifx\csname <font>\endcsname\relax`) then becomes 2.2's
    first-use contribution keyed by the identity.
- **To verify before building:** what a font control sequence's value
  holds today (`crate::fonts`). spec-picture-child.md §5 says "the font's
  number by load order", in which case the first step is the identity
  value. Another question is whether anything the TeX code can read
  (`\fontname`, `\the\font` in `\message`/`\write`) prints the number.
  Such a read reads the fold and depends on order, as it does in TeX.

**Exact because:**
- the identity is what the font *is*;
- the number is computed in TeX's order, never at the first-use read;
- the log lines are the first loader's, as in 2.2.

## 3. Order of building

1. The first-use contribution in the engine: a contribution kind with
   "first in order wins; later identical ones become reads of it". It
   covers 2.2 and 2.3, with generic detection in the interpreter.
   `MT@font@list` is the most frequent picture move in the traces.
2. 2.1, the dead `\csname` read: small, interpreter-only.
3. 2.4 needs the font-identity step first. It is the largest change,
   and touches the PDF writer's font numbering for pdfTeX.

Measure each as before: Grail -j8 wall, kept/wall, wasted seconds,
picture runs, md5 at -j1/-j8/-j16, and edit times.

## 4. What the traces of dev show (agent firstuse, 2026-11-14)

Dev 9150034b9, acclnode11, Shelf's files, a profile+observe release
build, Grail at -j8 with `PHITEX_RUN_LOG` (one build; the runs and the
field that woke each are from the run log, the chain from the
critical-path script):

- wall 15.5 s, busy 34.6 s, kept 7.4 s; picture children 25 runs of
  13 nodes, 70% of their time thrown away;
- reruns woken by a first-use field (font list, font control sequence,
  font codes, pgf's arrow cache):
  - before the citations are defined (the first pass, to about 11.5 s):
    about 1.3 s of runs; on the chain only picture 719 (484 ms, woken by
    `cs:pgf@arrow@id@count`) and picture 1326 (126 ms, `MT@font@list`);
  - after (the second pass): about 3.1 s of runs, on the chain pictures
    930 (921 ms, `MT@font@list`) and 983 (662 + 674 ms,
    `cs:TU/LinLibertine(0)/b/n/8`): about 2.3 s of the 15.5 s.

### 4.1 Two corrections

1. **pgf's arrow cache is no `\ifcsname X ... \xdef X`.**
   `\pgfarrows@getid` does `\global\let\pgf@arrow@id\csname<full name>\endcsname`,
   then `\ifx\pgf@arrow@id\relax \pgf@arrows@instantiate{#1}\fi`, so
   the guard reaches the test through a `\let`, with a global definition
   in between. `\pgf@arrows@instantiate` allocates the tip's id from the
   global counter `\pgf@arrow@id@count`, and every name it defines
   (`pgf@ar@saves@<id>`, `pgf@ar@hull@<id>`, `pgf@ar@ends@<id>`,
   `pgf@ar@visual@<id>`, `pgf@ar@inst@code@<id>`, `pgf@ar@cache@<id>`)
   carries that id; it also leaves `\pgfutil@tempcnta` set locally.
   Two pictures' blocks make equal definitions only when they
   instantiate their tips in the same order from the same count. And
   the read that moved in 719 is the block's read of the counter, not
   the guard: the block's own reads have to count only while the guard
   answers absent (§5).
2. **The second pass's flips go the other way (present to absent).** In
   the first pass an undefined `\cite` prints a bold `?` (LaTeX's
   `\@citex`), so node 250 (evaluation.tex's first `\cite`) is the first
   use of the bold Libertine and of its microtype setup. Once `grail.aux`
   is read back the citations are numbers, node 250 uses no bold, and the
   pictures after it become the first users: they skipped the block on
   their first run and must now run it. No first-use contribution removes
   that rerun; the run that skipped never ran the block. Going back to a
   checkpoint at the guard and cutting off once the state agrees again
   (§10 of spec-resume-moved-read.md, its stage 3) is the only way seen,
   and the checkpoints were measured there: no gain on Grail and 3-4x
   memory. Not pursued.

So §2.2-§2.4 together would take at most about 0.6 s off Grail's -j8
chain (719's and 1326's reruns). Most of the chain is placement:
the class (1.3 s), then the pictures 641, 719, 930, 983 and 1312 made
one after another as their figures' runs reach them, then three runs of
about 1.2 s each at the page layer's frontier (spec-picture-child §8.5).

## 5. The first-use read as worked out (parked)

**Engine.** One generic read-path step, `Step::FirstUse(spec)`, with
spec = [guard field X, own value v_X, the block's global definitions
[(Y, v_Y)], the block's reads [(R, path, seen)]]. Its answer where the
reader stands is true iff

    (X absent and every R still answers its seen) or (X = v_X and every Y = v_Y)

The run files one read through it for each field involved (X, every Y,
every R), seen true, in place of its plain reads of X and of the block's
reads. A walk or a stands check evaluates it where the reader stands,
reading those fields at the reader's anchor one segment lock at a time
after the commit's lock (a client path, as `Step::Derived` reads its
second field today). Nothing else is filed: a later contributor keeps
its block's definitions in its own segment under its own commit lock;
they are equal to the first's, so a reader after it sees the same value
whoever defined it, and a change of the first's makes some Y differ,
which refutes it as today. No global lock, no fold in document order.

**Log lines.** A block's log events are contributed as one guarded
event [X, anchor node, v_X, events] in the contributor's own place in
`log` (its segment; for a picture child, its output, which the parent
applies in place). The log is laid out once over the folded stream: for
each guarded event the layout node reads X at the guard's anchor
(`Ctx::read_at(X, At::Before(anchor))`) and prints the events where they
stand if X is absent there (they are the first contributor's, in
pdfTeX's place) or drops them if it is v_X. Those reads are its own, so
a first contributor that appears or goes asks it again.

**The block, in the interpreter, by no package's names.** The guard is a
read of X answered undefined (`\csname`, `\ifcsname`, `\ifdefined`,
`\ifx`, followed through one `\let`; microtype's membership through
`Run::clist_has`); the block is the branch of that conditional, to its
`\fi`. It is a first-use block only if all hold, else its reads stay as
today:

- the other branch is empty, and the `\fi` ends at the input level of
  the test;
- no list material, `\write`, `\special`, insert or mark, no font loaded
  (until §2.4's identity), no `\tracingassigns`/`\tracingrestores`;
- the bindings it leaves locally are dead: their locations are marked
  so that the run's next touch goes through `Run::load_slow`, where a
  read of one disqualifies the block;
- a read of the block touched again after it becomes a plain read
  there (the same marking);
- microtype's append becomes an append-if-absent relation: a second
  contributor's plain append would hold the font twice, unlike TeX.

## 6. Order now

1. §2.1, built (§7).
2. §2.2-§2.4 parked: about 0.6 s of Grail's -j8 chain at most (§4).
3. The pass-two flips (§4.1, 2): not pursued, see there.
4. Grail's chain: placing picture children early
   (spec-picture-child §8.5), the next target.

## 7. Built (agent firstuse, 2026-11-14)

**§2.1, the `\csname` bound at once** (`Run::csname_defer`,
`Run::csname_force`). `cs_name_end` puts its look-up off where the run
has not touched the name, holds no pending append on it, and neither
`\tracingassigns` nor `\tracingrestores` is positive. It is made, as
§372 makes it, at the first of: a touch of the location
(`Run::load_slow`, `Run::touch`, the name fetched as a command,
`set_cur_cs_rest`), a local binding of it, any command but an
assignment (`\global`, `\let`, `\def`, `\chardef`, `\font`, `\read`),
the end of the command it was put off before, or the run's exits
(`Run::run_all`). A global binding of the name drops it unread. One put
off inside a command (the main loop's look ahead past characters,
§1038) waits for the command that look ahead backed up. Test
`latex::a_csname_bound_globally_at_once_reads_nothing`.

**What Grail's chain held at -j8 on dev 9150034b9** (found while
measuring): three resume runs of 1.1-1.3 s each, one after another,
thrown away. Each read a continuation's state that its placer replaced
9 ms later (acmart's `\Sectionformat` let to
`\ACM@NR@adjustedSectionformat` and not back), so `\realSectionformat`
called itself with an argument one token longer a level, until "TeX
capacity exceeded [main memory size=5000000]": 5 million tokens copied
in about 10 000 commands and calls. A first run's reads are filed
nowhere a walk can re-ask, so only `Ctx::recheck` could stop it, at
powers of two of its work ticks, and the ticks counted commands and
calls, not tokens.

Counting the tokens a macro call with arguments writes (`Run::tok_work`,
a tick every 8192, the rest carried) stops such a run at the recheck
after its read moved. On dev 98ea43a63 (acclnode11, Shelf's files,
release, warm format, interleaved, median of 3): Grail -j1 12.32 /
12.26 s, -j8 13.72 / 11.60 s, -j16 13.79 / 11.88 s; amsldoc -j1 1.78 /
1.78 s, -j8 2.09 / 2.22 s (2.01-2.11 / 2.07-2.36), -j16 2.33 / 2.35 s.
Dev with j8-step2 reverted measured Grail -j8 11.30 s and -j16 11.56 s:
its timing is what brings the runaways. The PDF and log md5s are the same
base and new at each -j; pictochrono-doc and pgf-umlcd-manual equal
pdfTeX's at -j4 and -j8, three sweeps each. Test
`latex::a_macro_call_counts_its_tokens_toward_the_runs_checks`.

Looking at a run's reads more often cost more than it saved: every
`reads / 1024` checks, Grail -j8 11.4 -> 20.6 s; in first runs only,
16.3 s. Ctx::recheck stays at powers of two.

## 8. pgf's arrow ids: an exact relation, worked out and not built (agent early, 2026-11-14)

What pgf does (pgfcorearrows.code.tex:632-700):

- `\pgfarrows@getid` does `\global\let\pgf@arrow@id\csname<fullname>\endcsname`,
  then `\ifx\pgf@arrow@id\relax` calls `\pgf@arrows@instantiate`.
- `\pgf@arrows@instantiate` sets `\pgfutil@tempcnta` to `\pgf@arrow@id@count`,
  advances it by one, then `\xdef\pgf@arrow@id@count{\the\pgfutil@tempcnta}`.
  It then does `\global\let\<fullname>` to the count, and defines globally
  `pgf@ar@{saves,hull,ends,visual,inst@code,cache}@<id>`.
- Every later use reaches the tip's data through
  `\csname pgf@ar@...@\pgf@arrow@id\endcsname`.

The id is the tip's rank among first instantiations in text order. Two
pictures that first use the same tip define equal bodies under different
names, and every tip after them shifts by one, so §5's equal-definitions
check fails (§4.1, 1).

An exact relation needs all three of these:

1. **The count as a fold.** `\pgf@arrow@id@count` read only to be stepped
   (`tempcnta := count; \advance by 1; \xdef count{\the tempcnta}`) becomes a
   +1 relation on a macro that holds a decimal, its base unread, as
   `State::add` does for count registers. The shape can be detected
   without pgf's names.
2. **The id as a symbol.** It is "the count at this node plus k"
   (`crate::defer`'s `Sym`). The names built from it are derived names read
   through the symbol (`Step::Derived`, as
   `defer::a_name_built_from_a_stepped_counter_reads_through_the_name` does
   for `\csname pg@\number\cn`). A picture's own definitions then stay put
   when an earlier picture's instantiations come or go; only the symbol's
   resolution moves.
3. **§5's guarded contribution on top.** When an earlier picture first uses
   the same tip, TeX's later picture skips the block and uses the earlier
   id. A run that took the block made definitions TeX never makes and
   stepped the count once too often. The block's definitions must equal the
   first contributor's modulo the id symbol, and the step must count only
   for the first.

Three new mechanisms (a macro-number relation, symbolic csname ids in
definitions, a guarded contribution with renaming) for about one re-ask a
picture on Grail. Not built; `MT@font@list` (§2.2) comes first, and what
is left is measured after it.

## 9. What moved the pictures (2026-12-26)

### 9.1 The bound

`bench/par106/firstuse/bound.sh` builds a document as it is and with every
first use of a finished build (its fonts loaded and set up by microtype, its
arrow tips instantiated) made at `\begin{document}`: what a clean build takes
when no first use moves a picture. Grail on 75e837b0c (accl 58863, acclnode14,
medians of 7, s; the PDF is the same in all):

| | as it is | fonts first | tips first | both first |
|---|---|---|---|---|
| -j1 | 10.17 | 8.59 | 10.16 | 8.58 |
| -j8 | 8.28 | 5.65 | 7.09 | 5.07 |

### 9.2 Built: an append's base names

Most of the moves were not the question of §2.2 but the append after it.
`\xdef\MT@font@list{\MT@font@list\MT@font,}` is a relation (`Run::append_def`)
where no name in the list expands, and that was read as "the list holds no
name but those I checked" (`Step::Within`). So a font first used by one
picture asked every later picture that had added one of its own again, though
the new name expands no more than the others.

- **`Ctx::read_names`** (`Step::Names`) reads what the append needs: no name of
  the list, where the run reads it, expands. All the names are looked at each
  time the read is asked, a picture's figure's binding first, and each one's
  field gets a witness, as a derived read's has, so that its own change asks
  the run too. One read stands for what was a guarded read of each name
  (`Step::Member`, gone): that held while its name was off the list, and a
  meaning that moved meanwhile was seen by none once the name was back.
- **The run's own bindings.** TeX expands the list where the append stands. The
  read carries the names the run has bound there to what expands
  (`State::own_expanding`): a list that names one, then or once it has grown,
  does not pass. What the run appended before is looked at too
  (`Run::append_stays`); where a name of it expands now, the append before is
  made and the `\xdef` runs as any. Each append asks this anew, so the names
  are found among the run's definitions, not among all it touched, which took
  1% of a clean build.
- **The list's tail alone where an item is asked for** (`Run::append_tail`, once
  a run). The whole base was read again, each name looked up, whenever a run
  with an append pending selected a font: a third of a picture's time.
- **`Ctx::placed_reads_hold` passes a names read over.** A figure's run goes
  on as if its picture were empty only where the child is sure to commit again.
  A names read's answer rests on the list as well, which can move back. Asked
  there, it left a figure without its picture, on reads that all held.

Clean builds, s, medians of 15, interleaved with dev at cb5b83b8d on one node
(accl 58967, acclnode13); every PDF equal:

| dev → here | -j1 | -j8 | -j16 |
|---|---|---|---|
| Grail | 10.05 → 8.77 | 7.65 → 5.66 | 7.72 → 5.99 |
| acm | 1.84 → 1.83 | 1.28 → 1.31 | 1.38 → 1.40 |
| amsldoc | 1.37 → 1.38 | 1.40 → 1.40 | 1.45 → 1.46 |
| para4000 | 1.49 → 1.49 | 0.47 → 0.47 | 0.45 → 0.45 |

### 9.3 Tried: the block of a first use

3967bb984 (reverted) builds §5 for a comma list, in both directions: a run
asks nothing, runs the block, adds the item where the list has not got it, and
records `[item there: each definition of the block reaches me as I made it; not
there: what the block read of them is as it was]` (`Step::FirstUse`). A picture
that finds the item there is given the fields as the first use found them. All
but a few of microtype's set-ups qualify, and the PDF is right, but Grail got
slower: -j1 8.79 -> 9.08, -j8 5.98 -> 7.90 (58891).

- One picture's run stopped five times over: most likely each time a
  definition reaching it was not yet the one it had made, where the run goes
  again at once. Not looked into.
- The second pass's flips stay: the font's own control sequence, §2.4, is asked
  as well (`cs:TU/LinLibertine(0)/b/n/8`). Its load leaves log lines, a mark on the
  main list and `fontlast`, each of which is the first load's alone.
- Tips need §8.

What is left to gain by all of it is about the distance from §9.2 to the bound.
