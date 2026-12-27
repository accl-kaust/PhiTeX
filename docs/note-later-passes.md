# The loop-back's later passes of a clean build (2026-12-27)

At -j8 the first pass is some 60% of a clean build of amsldoc or acm; the
passes after it ran nearly one node after another. What was changed:

1. **After the first pass, what stands past the page layer's frontier is the
   last pass's state**, whole, and most of it is this one's. A node that ran then
   runs on it, at most three times a pass (`sched::on_last_pass`), and only then
   waits for the frontier. Once and then held, Grail -j8 took 5.53 s against
   5.31; without end, amsldoc 10% longer. (Test
   `settle::a_node_past_the_frontier_runs_three_times_a_pass_on_the_last_passs_state`;
   `bench/par106/mutant-ahead.sh`: red with none and with no end.)
2. **A routine gives back the registers of the numbers an `\insert` names**
   (`Run::name_insert`, field `insclass:<n>`) and of those whose box it set, not
   of every number it set, and in the numbers' order. With `\count0` among them
   no two pages' give-backs were equal, no guess of one held, and each page
   waited for the routine before it. (Test
   `pages::a_routines_registers_of_a_class_named_later_reach_the_builder`, the DVI
   TeX's.)
3. **A register changed only in groups closed since is stepped as one never
   written** (`State::only_read`): hyperref's `{\advance\c@page\m@ne ...}` had
   made each routine's `\c@page` a value, where it is one more than whatever
   reaches it.
4. **In a later pass the page loop goes on on its guess** of what a routine
   gives back while the last four held (`Ops::give_back_streak`).

And two defects, both on dev before:

- **A kept read of the field a run parked on went unchecked** where the run was
  asked again for that read (`Node::kept_moved`; test
  `park::a_kept_read_of_the_field_parked_on_is_checked`). Grail's edited
  `\newcommand` at -j1 went from 590 to 316 ms with it (accl 59230).
- **An edited node that was cut was taken for settled as it committed**, its rest
  still to run (`sched::edited_goes_on`; test
  `block_heads::a_new_node_waits_for_the_rest_of_the_edited_node_before_it`). The
  paragraphs an edit made after `\begin{document}` ran beside its rest, on the
  state before it, and claimed the first use of a font and its ratios;
  `a_fonts_expansion_list_reader_does_not_run_again_when_a_first_ask_moves`
  failed for it 6 times in 1000 on dev. With the rests standing for the edited
  node, 0 in 1000 and then 1 in 1000 (accl 59197, mc 105362): the node was clean
  before its rests were marked, and counted for nothing between the two
  (`read::edited_before`; test
  `block_heads::a_new_node_waits_for_the_rest_of_a_rest_already_run`, 15 of 40
  runs red before, 0 of 60 after, mc 105375, 105396). A rest that ran before
  its placer was over is walked past to its own rests; no test tells that apart.

And one found as dev's lines of a cut file (`Run::cut_files`) met these rules:

- **On a clean build a document's rest at a cut is left as its text**
  (`Run::document_by_text`): the run after the cut stops at it and its
  paragraphs are nodes side by side. As a field of lines, one node after another
  read it, and acm's bibliography was a chain in each later pass: rules 1 to 4
  gave nothing at -j8, 1.26 s against 1.17 without the field (accl 59269).
  An edit's rest is the field: as pieces, acm's new `\cite` took 227 ms and not
  153 (accl 59294); now 264 and dev 257 on a busier node (accl 59304). Nor on
  one thread, where the pieces cost acm 3% and Grail 2% (accl 59274).

Open: Grail's edited package option at -j8 is slower than dev's in each of three
jobs, 72 ms against 62, 65 against 60, 129 against 117 (accl 59288, 59294,
59304), the ranges of the last two overlapping. Its cause was not looked for.

## Walls, s (accl 59280, medians of 9, dev 053056072 and new in turn)

| | dev -j1, -j8, -j16 | new | new / dev |
|---|---|---|---|
| acm | 1.778, 1.237, 1.357 | 1.767, 1.191, 1.293 | 0.99, 0.96, 0.95 |
| amsldoc | 1.379, 1.393, 1.421 | 1.378, 1.346, 1.386 | 1.00, 0.97, 0.98 |
| Grail | 8.627, 5.633, 5.823 | 8.569, 5.350, 5.522 | 0.99, 0.95, 0.95 |
| para4000 | 1.502, 0.476, 0.453 | 1.500, 0.472, 0.459 | 1.00, 0.99, 1.01 |

Against dev as it was before its lines of a cut file (b8d4a5f28), acm -j8 is 1.293
to 1.179, 0.91 (accl 59244): those lines had taken half of it.
