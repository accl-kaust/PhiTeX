#!/bin/bash
# wopen.sh FILE: the errors told of FILE (latex_write_file_ended's document),
# as it is and with a package loaded before its body, by the base (BASE_REV)
# and by this tree.
set -u
S=$r/summary.txt; export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 LC_ALL=C.UTF-8 NO_COLOR=1
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q ${BASE_REV:-d54b1d608}
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --profile fastdev -p phitex-cli --features phitex-tex/observe > "$r/b-$2.txt" 2>&1; mkdir -p "$w/n-$2"; cp "$w/t-$2/fastdev/phitex" "$w/n-$2/phitex"); }
b . new & b "$w/baset" base & wait
for v in base new; do for k in plain package; do
  rm -rf "$w/d"; mkdir "$w/d"; sed "$([ $k = package ] && echo '1a\\\\usepackage{verbatim}')" "$1" > "$w/d/wopen.tex"
  for j in 1 8; do echo "== $v $k j$j" >> "$S"; (cd "$w/d"; PHITEX_GRAPH=0 PHITEX_CACHE_DIR=$w/c-$v PHITEX_AUX_TRACE=1 "$w/n-$v/phitex" build --exact-pdf -j $j wopen.tex 2>&1 | tee "$r/$v-$k-j$j.txt" | grep -a "^error\|rror" | cut -c1-160 >> "$S"; md5sum < wopen.pdf >> "$S"; rm -f wopen.aux wopen-a.aux); done
done; done
# (pdflatex's own, its third run)
for k in plain package; do rm -rf "$w/d"; mkdir "$w/d"; sed "$([ $k = package ] && echo '1a\\\\usepackage{verbatim}')" "$1" > "$w/d/wopen.tex"; (cd "$w/d"; for i in 1 2 3; do pdflatex -interaction=nonstopmode wopen.tex > out.txt 2>&1; done; echo "== pdflatex $k" >> "$S"; grep -a "File ended" out.txt >> "$S"); done
exit 0
