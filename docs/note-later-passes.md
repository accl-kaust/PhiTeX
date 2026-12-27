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
  failed for it 6 times in 1000 on dev, 0 in 1000 here (accl 59197).

## Walls, s (accl 59207, medians of 9, dev b8d4a5f28 and new in turn)

| | dev | new | new / dev |
|---|---|---|---|
| acm -j1, -j8, -j16 | 1.829, 1.298, 1.384 | 1.835, 1.207, 1.295 | 1.00, 0.93, 0.94 |
| amsldoc | 1.369, 1.380, 1.415 | 1.374, 1.378, 1.349 | 1.00, 1.00, 0.95 |
| Grail | 8.753, 5.696, 5.871 | 8.755, 5.359, 5.523 | 1.00, 0.94, 0.94 |
| para4000 | 1.492, 0.473, 0.453 | 1.492, 0.474, 0.457 | 1.00, 1.00, 1.01 |

acm -j8 again, 41 builds of each: 1.281 and 1.161, 0.91 (accl 59210).
