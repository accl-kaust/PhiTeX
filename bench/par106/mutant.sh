#!/bin/bash
# mutant.sh: test NAME of crate CRATE's tests/FILE as it is, and with FROM made
# TO in SRC (it is to fail then).
export CARGO_TARGET_DIR=$w/t-mut; S=$r/summary.txt
t() { cargo test -q --release -p "$CRATE" --test "$FILE" "$NAME" > "$r/$1.txt" 2>&1; echo "$1 exit $?" | tee -a "$S"; grep '^test result\|panicked\|left\|right\|^error' "$r/$1.txt" | tee -a "$S"; }
t whole
cp "$SRC" "$w/mut-src"; python3 - "$SRC" "$FROM" "$TO" <<'P'
import sys
p,a,b=sys.argv[1:]; s=open(p).read(); assert s.count(a)==1,s.count(a); open(p,'w').write(s.replace(a,b))
P
t mutant; cp "$w/mut-src" "$SRC"
