#!/bin/bash
# slack.sh DOC...: slack.py on the base's profile build.
set -u
S=$r/summary.txt; . bench/par106/common.sh
for d in "$@"; do doc $d; m=$(main_of $d); python3 bench/par106/slack.py "$w/b/po/phitex" "$D/$d" $m "$w/slack" "$cores" --exact-pdf >> "$S" 2> "$r/$d.err"; tail -3 "$r/$d.err" >> "$S"; done
exit 0
