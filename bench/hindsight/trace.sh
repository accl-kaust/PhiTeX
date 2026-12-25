#!/bin/bash
# trace.sh: the hindsight oracle's data (docs/note-hindsight-slices.md), in
# an accl job on a kept workspace (ACCL_WS): the observe binary built
# incrementally, then for each document a -j1 build with PHITEX_HINDSIGHT
# (the def-use graph and the run times), another with PHITEX_SLICE too (the
# steps), and bench/hindsight/oracle.rs over them. DOCS: the documents,
# "name=ci/research/dir/main.tex" (this repository's) or "name=latex/dir/main.tex"
# (TeX Live's documentation), or a name main_of knows. LIST=1: only shows what
# TeX Live has. KEEP: the dumps stay in $w/dumps/<doc>.
set -u
S=$r/summary.txt; O=$r/log; mkdir -p "$O" "$w/dumps" "$w/docs"
say() { echo "$*" | tee -a "$S"; }
DIST=$(kpsewhich -var-value TEXMFDIST)
if [ -n "${LIST:-}" ]; then
  find "$DIST/doc" -name '*.tex' -size +60k | grep -E "$LIST" | xargs ls -la | awk '{print $5, $9}' | sort -n | tee "$r/list.txt"; ls "$w/course" | head -50; exit 0
fi
if [ -z "${NOBUILD:-}" ]; then
  CARGO_TARGET_DIR=$w/t-obs cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/observe > "$r/build.txt" 2>&1 || { say "build failed"; tail -40 "$r/build.txt"; exit 1; }
  mkdir -p "$w/b/obs"; cp "$w/t-obs/fastdev/phitex" "$w/b/obs/phitex"
fi
rustc -O -C target-cpu=native --edition 2024 -o "$w/b/oracle" bench/hindsight/oracle.rs > "$r/oracle-build.txt" 2>&1 || { say "oracle: not built"; tail -30 "$r/oracle-build.txt"; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=1500
doc() {
  local d=${1%%=*} m=${1#*=} src; local c=$w/cache-$d wd=$w/wd-$d out=$w/dumps/$d
  case $d in
    amsldoc) src=bench/amsldoc m=amsldoc.tex ;; para4000) src=$w/d-para m=para4000.tex; mkdir -p "$src"; cp bench/para4000.tex bench/macros.tex "$src/" 2>/dev/null ;;
    acm) src=ci/research/acmart m=sample-sigconf.tex ;; grail) src=$(ls -d "$w"/bin/*/docs/grail) m=grail.tex ;;
    cover) src=$w/course m=course.tex ;;
    *) case $m in ci/*) src=$(dirname "$m") ;; *) src=/usr/share/doc/texlive/$(dirname "$m") ;; esac; m=$(basename "$m") ;;
  esac
  if [ -z "${NODUMP:-}" ]; then
    mkdir -p "$out"; rm -f "$out"/*
    local k
    for k in warm dag slice; do
      rm -rf "$wd"; cp -rL "$src" "$wd"; [ $d != cover ] || rm -f "$wd"/ch[0-9]*.tex; [ $k = warm ] || rm -rf "$c/docs"
      (cd "$wd" && case $k in dag) export PHITEX_HINDSIGHT=$out/dag ;; slice) export PHITEX_HINDSIGHT=$out/tr PHITEX_SLICE=1 ;; esac
        PHITEX_CACHE_DIR=$c bash -c 'TIMEFORMAT="%R %U"; time timeout 1600 '"$w"'/b/obs/phitex build --exact-pdf --no-synctex -j 1 '"$m"' > out.txt 2> err.txt' 2> t.txt; echo $? > e.txt)
      say "$d $k exit $(cat "$wd/e.txt") wall/user $(tail -1 "$wd/t.txt") md5 $(md5sum < "$wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"
      [ "$(cat "$wd/e.txt")" = 0 ] || tail -5 "$wd/err.txt" | tee -a "$S"
    done
    # (what each loop-back pass re-asked: pass, own, field, readers; the values stay in the job)
    grep -a '^L' "$out/dag" | awk -F'\t' '{f=$5; gsub(/"/,"",f); k=$2" own"$3" "f; c[k]++; if(!(k in s)) s[k]=substr($7,1,110)" => "substr($8,1,160)} END{for(k in c) print c[k], k, "|", s[k]}' | sort -k2,2n -k1,1nr | head -150 > "$O/$d-passes.txt"
    grep -a '^H' "$out/dag" | awk -F'\t' '{k="pass "$13" "$3; n[k]++; t[k]+=$5} END{for(k in n) printf "%s: %d runs %.0f ms\n", k, n[k], t[k]/1e6}' | sort > "$O/$d-hist.txt"
    # (the longest reruns: whether their products moved: definitions, contributions, output)
    grep -a '^H' "$out/dag" | awk -F'\t' '$9 != "-" && $5 > 2e7 {printf "%s %s pass %s %.0f ms woken by %s %s; products the same %s %s\n", $3, $2, $13, $5/1e6, $6, $7, $9, $12}' | sort -t' ' -k5,5nr | head -40 > "$O/$d-reruns.txt"
    ls -la "$out" | awk -v d="$d" 'NR>3{print d, $9, $5}' | tee -a "$S"
  fi
  [ -x "$w/b/oracle" ] && timeout 1500 "$w/b/oracle" "$out" ${ORACLE:-} --learn "$out/macros.tsv" 2> "$O/$d.err" | tee "$out/report.txt" > "$O/$d.txt"
}
# (LOO=1: the reports again, each with the macros that no other document's
# slice needed a call of, bench/hindsight/loo.py: the hold-out)
if [ -n "${LOO:-}" ]; then
  for t in 0 0.01; do
    python3 bench/hindsight/loo.py "$w/dumps" $t $DOCS
    for d in $DOCS; do
      timeout 1500 "$w/b/oracle" "$w/dumps/$d" --quick --slices --rules "$w/dumps/$d/rules.tsv" > "$O/$d-loo-$t.txt" 2> "$O/$d-loo.err" & [ -n "${PAR:-}" ] || wait
    done; wait
  done
  exit 0
fi
for d in $DOCS; do doc "$d" & [ -n "${PAR:-}" ] || wait; done; wait
exit 0
