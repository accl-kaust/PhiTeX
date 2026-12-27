#!/bin/bash
# endcheck.sh DOC...: editend.sh (RUN: another script of bench/par106) of the end check's branch (CHECK_REV, not to
# merge) on this tree: its changes since it left this branch applied to the
# job's own copy, then every read asked again at the end of every evaluation.
set -u
c=${CHECK_REV:-b526a93b3}
git diff "$(git merge-base HEAD $c)" $c > "$r/endcheck.patch" && git apply --3way "$r/endcheck.patch" || { echo "the end check does not apply" | tee "$r/summary.txt"; exit 1; }
exec bash bench/par106/${RUN:-editend.sh} "$@"
