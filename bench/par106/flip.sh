#!/bin/bash
# flip.sh: documents whose read-back files never settle (flip.py) against latexmk,
# clean at each -j of JS, N times, on starts where the engine keeps them, and in a watch.
set -u
S=$r/summary.txt
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" | tee "$S"; exit 1; }
mkdir -p "$w/bin1" "$w/f" "$r/log"; cp "$w/t/release/phitex" "$w/bin1/phitex"
. bench/par106/common.sh
[ -n "${VIEW:-}" ] || python3 -I -c "import runpy, sys; sys.path.insert(0, 'bench/par106'); sys.argv = sys.argv[1:]; runpy.run_path('bench/par106/flip.py', run_name='__main__')" bench/par106/flip.py "$w/bin1/phitex" "$w/f" "$r/log" "$cores" "${N:-10}" "${JS:-1 8 16}" >> "$S" 2>&1
[ -z "${VIEW:-}" ] || python3 -I -c "import runpy, sys; sys.path.insert(0, 'bench/par106'); sys.argv = sys.argv[1:]; runpy.run_path('bench/par106/flipview.py', run_name='__main__')" bench/par106/flipview.py "$w/bin1/phitex" "$w/f" "$r/log" "$cores" "${JS:-1 8 16}" >> "$S" 2>&1
