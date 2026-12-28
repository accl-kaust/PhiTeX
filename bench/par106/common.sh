# sourced: the binaries ($w/b/NAME/phitex: the program's own name says what
# it is), one thread of each core of the allocation ($cores), the documents
# ($D/NAME) and the environment.
mkdir -p "$w/b"
for s in "$w"/bin/*/{rel,po,base,new,newpo}; do [ -f "$s" ] && mkdir -p "$w/b/$(basename "$s")" && cp "$s" "$w/b/$(basename "$s")/phitex"; done
say() { echo "$*" | tee -a "$S"; }
cores=$(lscpu -p=CPU,CORE,SOCKET | grep -v '^#' | awk -F, -v al="$(taskset -pc $$ | sed 's/.*: //')" '
  BEGIN { n = split(al, p, ","); for (i = 1; i <= n; i++) { m = split(p[i], q, "-"); for (c = q[1]; c <= (m > 1 ? q[2] : q[1]); c++) ok[c] = 1 } }
  ok[$1] && !seen[$2 "/" $3]++ { printf "%s%s", s, $1; s = "," }')
D=$w/docs; mkdir -p "$D"
main_of() { case $1 in acm) echo sample-sigconf.tex ;; cover) echo course.tex ;; circuitikz) echo circuitikzmanual.tex ;; *) echo $1.tex ;; esac; }
doc() {
  case $1 in
    amsldoc) cp -r bench/amsldoc "$D/" ;;
    acm) cp -r ci/research/acmart "$D/acm" ;;
    para4000) mkdir -p "$D/para4000"; cp bench/para4000.tex bench/macros.tex "$D/para4000/" ;;
    circuitikz) cp -rL /usr/share/doc/texlive/latex/circuitikz "$D/"; chmod -R u+w "$D/circuitikz" ;;
    cover) cp -r "$w/course" "$D/cover" ;;
    *) for s in "$w"/bin/*/docs/$1; do [ -d "$s" ] && cp -a "$s" "$D/$1"; done ;;
  esac
}
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LANG=C.UTF-8 LC_ALL=C.UTF-8 PHITEX_TIME_LIMIT_SECS=600
say "node $(cat /etc/hostname 2>/dev/null), $(lscpu | sed -n 's/^Model name: *//p'), cores $cores, load $(cut -d' ' -f1 /proc/loadavg)"
