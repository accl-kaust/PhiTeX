#!/bin/bash
# startmut.sh: phitex-defuse's tests of starts REPS times, then with what a refuted start made not waited for (that test's red wanted); each run ends after 60 s, a hang said.
S=$r/summary.txt; exe() { cargo test -q --release -p phitex-defuse --test tests --no-run --message-format=json 2> "$r/b.txt" | grep '"kind":\["test"\]' | grep -o '"executable":"[^"]*"' | tail -1 | cut -d'"' -f4; }
q() { for i in $(seq $1); do timeout 60 "$X" start:: --nocapture > "$w/o" 2>&1; e=$?; [ $e = 124 ] && { echo "HANG, begun and not ended: $(grep -aE '^test ' "$w/o" | grep -av ' ok' | head -3 | tr '\n' ' ')"; } || grep -aE "^test result|panicked" "$w/o" | sed 's/finished in.*//;s/([0-9]*)//'; done | sort | uniq -c | sort -rn | head -6; }
X=$(exe); { echo here; q ${REPS:-40}; } | tee -a "$S"
cp crates/core/defuse/src/start.rs "$w/k.rs"; sed -i "s/^    crate::sched::mark_edited(eng, n);/    let _ = (eng, n);/" crates/core/defuse/src/start.rs
X=$(exe); { echo "not waited for"; q 5; } | tee -a "$S"; cp "$w/k.rs" crates/core/defuse/src/start.rs; touch crates/core/defuse/src/start.rs
