#!/bin/bash
# startloop.sh: N clean builds of each of DOCS on its starts at -j J, for each
# variant of ENVS ("A=1;B=2", "-" for none), every PDF's md5 against the build
# with no start; the log and the engine's reports of those that failed are kept.
# Every build is asked at its end for reads that hold no more (PHITEX_END_CHECK),
# and a wrong PDF is kept, with the right one, and the line as it ended
# (PHITEX_END_LINE: compare with DOC-line.gz, a right build's; its log DOC-err.gz). PAR=n: n builds at a time.
# EDIT="kind ...": the text edited (redo.py; - for not) after its starts were written.
# A build whose report of its starts is not found is said, its log kept.
# KEEP=n: the log of a build of more than n runs is kept (DOC-many-I.gz).
# OUTJ=n: the starts are those a build at -j n leaves (8).
# TAIL=n: the last n lines of a failed build's log.
# LOGS=1: a profile build (add PHITEX_RUN_LOG=1 PHITEX_RUNS_PER_NODE=n to ENVS).
set -u
R=$PWD; S=$r/summary.txt; mkdir -p "$r"; N=${N:-100} DOCS=${DOCS:-amsldoc} J=${J:-8} ENVS=${ENVS:--}
say() { echo "$*" | tee -a "$S"; }
CARGO_TARGET_DIR=$w/t-${LOGS:+po}rel cargo build -q --release -p phitex-cli ${LOGS:+--features phitex-tex/profile,phitex-tex/observe} > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt"; exit 1; }
rm -rf "$w/b" "$w"/first-* "$w"/c-* "$w/docs"; mkdir -p "$w/b"; cp "$w/t-${LOGS:+po}rel/release/phitex" "$w/b/phitex"
D=$w/docs; mkdir -p "$D"/{amsldoc,para4000,acm}
cp -r bench/amsldoc/. "$D/amsldoc/"; [ -f "$D/amsldoc/amsldoc.tex" ] || cp "$(find "$(kpsewhich -var-value TEXMFDIST)" -name amsldoc.tex | head -1)" "$D/amsldoc/"
cp bench/para4000.tex bench/macros.tex "$D/para4000/" 2>/dev/null; cp -r ci/research/acmart/. "$D/acm/"
for x in "$w"/bin/*/docs/*/; do [ -d "$x" ] && mkdir -p "$D/$(basename "$x")" && cp -a "$x." "$D/$(basename "$x")/"; done
rm -rf "$w/docs0"; cp -a "$D" "$w/docs0"
main_of() { case $1 in acm) echo sample-sigconf.tex ;; *) echo $1.tex ;; esac; }
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600 PHITEX_STARTS=0  # (those of STARTS_IN alone)
bad=0
b() {  # DOC J [env...]: leaves $e, $m5
  local d=$1 j=$2 m; shift 2; m=$(main_of $d); rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; [ -d "$w/c-$d" ] && cp -a "$w/c-$d" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd" && env PHITEX_CACHE_DIR=$w/cc "$@" timeout ${LIMIT:-60} "$w/b/phitex" build -v --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt); e=$?; m5=$(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)
}
for de in $(for d in $DOCS; do for k in $(echo ${EDIT:--} | tr , " "); do echo $d/$k; done; done); do d=${de%/*} EDIT=${de#*/}; [ $EDIT = - ] && EDIT=; rm -rf "$D/$d"; cp -a "$w/docs0/$d" "$D/$d"
  rm -rf "$w/c-$d"; b $d 8; while pgrep -f "^$w/b/phitex " > /dev/null; do sleep 0.05; done; cp -a "$w/cc" "$w/c-$d"; rm -rf "$w/c-$d/docs"; b $d ${OUTJ:-8} PHITEX_STARTS_OUT=$w/starts-$d PHITEX_END_LINE=$w/out-line.txt; gzip -c "$w/out-line.txt" > "$r/$d-out-line.gz"; [ -n "${EDIT:-}" ] && { python3 -I bench/par106/redo.py edit "$D/$d" "$(main_of $d)" $EDIT || exit 1; b $d 1; }; want=$m5; say "$d${EDIT:+ $EDIT} j1 md5 $want exit $e"; cp "$w/wd/$(basename "$(main_of $d)" .tex).pdf" "$r/$d-right.pdf"
  IFS=';' read -ra vs <<< "$ENVS"
  for v in "${vs[@]}"; do x=$v; [ "$v" = - ] && x=A=1; f=0 q=0 runs=""
    one() {  # SLOT: every PAR-th build, each with a folder of its own
      local w0=$w i; mkdir -p "$w0/s$1"
      # (one that took the graph the build before it saved meanwhile in this
      # cache ran on no start: made again)
      for i in $(seq $1 ${PAR:-1} $N); do while :; do (
        w=$w0/s$1; ln -sfn "$w0/b" "$w/b"; ln -sfn "$w0/c-$d" "$w/c-$d"; cp -aL "$w0/c-$d" "$w/cc.new"
        rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; mv "$w/cc.new" "$w/cc"; m=$(main_of $d); rm -f "$w/wd/${m%.tex}.pdf"
        rm -f "$w/line.txt"; (cd "$w/wd" && env PHITEX_CACHE_DIR=$w/cc PHITEX_END_CHECK=1 PHITEX_END_LINE=$w/line.txt PHITEX_STARTS_REPORT=1 PHITEX_STARTS_IN=$w0/starts-$d $x timeout ${LIMIT:-60} "$w/b/phitex" build -v --exact-pdf --no-synctex -j $J $m > out.txt 2> err.txt); e=$?
        grep -aq "^  graph: loaded" "$w/wd/err.txt" && exit 7
        m5=$(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10); n=$(sed -n 's/^starts:.*nodes, \([0-9]*\) runs.*/\1/p' "$w/wd/err.txt" | head -1); c=$(grep -ac "^end-check" "$w/wd/err.txt")
        echo "$i $e ${m5:-none} ${n:--} $c" >> "$w0/res.txt"
        [ -n "$n" ] || { gzip -c "$w/wd/err.txt" > "$r/$d-${EDIT:-none}-j$J-noreport-$i.gz"; say "no report: $d j$J build $i exit $e md5 $m5"; }
        if [ $e != 0 ] || [ "$m5" != "$want" ] || [ "$c" != 0 ]; then
          x1=${v//[^A-Za-z0-9]/_}; k=$r/$d-${EDIT:+$EDIT-}j$J-${x1:0:40}-$i; mkdir -p "$k"; tail -n ${TAIL:-1000000} "$w/wd/err.txt" | gzip -c > "$k/err.gz"; cp "$w/wd/${m%.tex}.pdf" "$k/" 2>/dev/null; cp -r "$w/cc/reports" "$k/" 2>/dev/null; gzip -c "$w/line.txt" > "$k/line.gz"
          say "BAD $d${EDIT:+ $EDIT} j$J [$v] build $i exit $e md5 $m5 end-check $c: $(grep -am2 '^end-check' "$w/wd/err.txt" | cut -c1-300 | tr '\n' '|')"
        elif [ -n "${KEEP:-}" ] && [ "${n:-0}" -gt "$KEEP" ]; then gzip -c "$w/wd/err.txt" > "$r/$d${EDIT:+-$EDIT}-many-$i.gz"
        elif mkdir "$w0/first-$d-${EDIT:-none}" 2>/dev/null; then gzip -c "$w/wd/err.txt" > "$r/$d${EDIT:+-$EDIT}-err.gz"; gzip -c "$w/line.txt" > "$r/$d${EDIT:+-$EDIT}-line.gz"
        fi); [ $? = 7 ] || break; done; done
    }
    rm -f "$w/res.txt"; for k in $(seq ${PAR:-1}); do one $k & done; wait
    f=$(awk '$2!=0' "$w/res.txt" | wc -l) q=$(awk -v m="$want" '$2==0 && ($3!=m || $5!=0)' "$w/res.txt" | wc -l) runs=$(awk '$4!="-"{print $4}' "$w/res.txt")
    [ $f = 0 ] && [ $q = 0 ] || bad=1
    say "$d${EDIT:+ $EDIT} j$J [$v] $N builds: $f failed, $q wrong; runs min/median/max $(echo $runs | tr ' ' '\n' | sort -n | awk '{a[NR]=$1} END{print a[1], a[int((NR+1)/2)], a[NR]}')"
  done
done
exit $bad
