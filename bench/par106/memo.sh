#!/bin/bash
# memo.sh DOC...: (a kept workspace) try.sh with the loads' kept runs applied,
# then with each run all the same and compared (PHITEX_MEMO_CHECK).
ENVS="PHITEX_PKG_STATS=1 PHITEX_PKG_TRACE=1" JS="1 8" GREP="^pkgmemo|panick|^memo-check|^PKG" bash bench/par106/try.sh "$@"
mv "$r/log" "$r/log-applied"; mv "$r/summary.txt" "$r/s1"
ENVS="PHITEX_PKG_STATS=1 PHITEX_PKG_TRACE=1 PHITEX_MEMO_CHECK=1" JS="1 8" GREP="^pkgmemo|panick|^memo-check" bash bench/par106/try.sh "$@"
cat "$r/s1" <(echo "=== checked") "$r/summary.txt" > "$r/s2"; rm "$r/s1"; mv "$r/s2" "$r/summary.txt"
exit 0
