#!/bin/bash
# try.sh DOC...: (a kept workspace) the fastdev build with the traces, one
# warm build of each DOC and one with ENVS set, its stderr kept.
#   ENVS="A=1 B=2" JS="1 8" bash bench/par106/try.sh acm
set -u
O=$r/log; mkdir -p "$O"; S=$r/summary.txt; JS=${JS:-1}
cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { grep -m20 -A12 "^error" "$r/build.txt" | tee "$S"; exit 1; }
rm -rf "$w/bin/try" "$w/docs" "$w"/tc-*; mkdir -p "$w/bin/try"; cp "${CARGO_TARGET_DIR:-target}/fastdev/phitex" "$w/bin/try/po"
. bench/par106/common.sh
for d in "$@"; do
  doc $d; m=$(main_of $d); c=$w/tc-$d
  for j in 8 $JS; do
    rm -rf "$w/wd"; cp -a "$D/$d" "$w/wd"; rm -f "$w/wd/${m%.tex}.pdf"; rm -rf "$c/docs"
    (cd "$w/wd" && env PHITEX_CACHE_DIR=$c ${ENVS:-} "$w/b/po/phitex" build --exact-pdf --no-synctex -j $j $m > "$O/$d-j$j.out" 2> "$O/$d-j$j.err"); e=$?
    say "$d j$j exit $e md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"
    [ $e = 0 ] || tail -5 "$O/$d-j$j.err" "$O/$d-j$j.out" | cut -c1-400 | tee -a "$S"
  done
done
[ -n "${GREP:-}" ] && grep -hE "$GREP" "$O"/*.err | cut -c1-${CUT:-1800} | head -${N:-120} >> "$S"
find "$w"/tc-* -path "*.pkgmemo*" -type f -printf "%s %P\n" >> "$S"
exit 0
