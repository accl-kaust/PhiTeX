#!/bin/bash
# loop.sh: N clean builds of each of DOCS at -j J, K at a time, by REV's binary
# (this tree's where not given), each PDF against a -j1 build's; ENVS="A=1+B=2"
# for the builds; what a wrong one said is kept.
set -u
S=$r/summary.txt; N=${N:-100} J=${J:-8} K=${K:-4} DOCS=${DOCS:-amsldoc}; ENVS=${ENVS:-A=1}
if [ -n "${REV:-}" ]; then rm -rf "$w/src-$REV"; mkdir -p "$w/src-$REV"; git archive "$REV" | tar x -C "$w/src-$REV"; cd "$w/src-$REV"; fi
CARGO_TARGET_DIR=$w/t-${REV:-new} cargo build -q --release -p phitex-cli ${FEAT:+--features $FEAT} > "$r/build.txt" 2>&1 || { grep -A12 '^error' "$r/build.txt" | head -40 | tee "$S"; exit 1; }
cd - > /dev/null 2>&1; . bench/par106/common.sh; P=$w/t-${REV:-new}/release/phitex
one() { local d=$1 j=$2 u=$w/loop/$1-$3 m; shift 3; m=$(main_of $d); mkdir -p "$u"; cp -a "$D/$d" "$u/wd"; [ -d "$w/loop/c-$d" ] && cp -a "$w/loop/c-$d" "$u/cc"; rm -f "$u/wd/${m%.tex}.pdf"
  (cd "$u/wd"; env PHITEX_CACHE_DIR=$u/cc PHITEX_GRAPH=sync PHITEX_END_CHECK=1 "$@" timeout ${LIMIT:-60} bash "$w/loop/watch.sh" ${LIMIT:-60} "$P" build --exact-pdf --no-synctex -j $j "$m" > out.txt 2> err.txt; echo "$? $(md5sum < "${m%.tex}.pdf" 2>/dev/null | cut -c1-10)" > "$u/r"); }
rm -rf "$w/loop"; mkdir -p "$w/loop"
# (a build about to be cut off says what its threads did for 2 s)
cat > "$w/loop/watch.sh" <<'E'
L=$1; shift; "$@" & p=$!; trap 'kill -9 $p' TERM
( sleep $((L-8)); t() { for f in /proc/$p/task/*; do echo "$(cut -d' ' -f3,14,15 "$f/stat") $(cat "$f/comm") $(cat "$f/wchan")"; done; }
  [ -d /proc/$p ] && { echo "threads of a build cut off (state utime stime name wchan), twice in 2 s:"; t; sleep 2; echo --; t; } >&2 ) & k=$!
wait $p; e=$?; kill $k 2> /dev/null; exit $e
E
for d in ${DOCS//,/ }; do doc $d; one $d 8 warm A=1; cp -a "$w/loop/$d-warm/cc" "$w/loop/c-$d"; rm -rf "$w/loop/c-$d/docs"
  # (without the kept package loads; KEPT=1 with them)
  [ -n "${KEPT:-}" ] || find "$w/loop/c-$d" \( -name '*.pkgmemo' -o -name '*.pkgrecs' \) -prune -exec rm -rf {} +; one $d 1 one A=1; want=$(cat "$w/loop/$d-one/r"); say "$d want $want"; bad=0; lost=0; made=0; i=0
  while [ $i -lt $N ]; do ps=(); for k in $(seq $K); do one $d $J $((i+k)) ${ENVS//+/ } & ps+=($!); done; wait "${ps[@]}"
    for k in $(seq $K); do u=$w/loop/$d-$((i+k)); c=$(grep -ac '^end-check:' "$u/wd/err.txt"); grep -aq '^end-checked' "$u/wd/err.txt" && made=$((made+1)); if [ "$(cat "$u/r")" != "$want" ] || [ $c != 0 ]; then
      # (dev's own till claim-stood lands: siblings taken by a run stopped after)
      why=; grep -aqs 'Missing .begin{document}' "$u/wd/out.txt" "$u/wd/err.txt" && { why=" (lost \\begin{document})"; lost=$((lost+1)); }
      bad=$((bad+1)); say "BAD$why $d $((i+k)): $(cat "$u/r"), $c reads that do not hold"; grep -a '^end-check' "$u/wd/err.txt" | head -3 | cut -c1-300 | tee -a "$S"; mkdir -p "$r/bad"; cat "$u/wd/out.txt" "$u/wd/err.txt" | gzip > "$r/bad/$d-$((i+k)).gz"; gzip -c "$u"/wd/*.log > "$r/bad/$d-$((i+k)).log.gz" 2>/dev/null; fi; rm -rf "$u"; done
    i=$((i+K)); [ $bad -ge ${MAXBAD:-8} ] && break; done
  say "$d j$J ${REV:-new} $ENVS: $i builds, $bad bad, $lost of them lost \\begin{document}; end check made in $made"; done
