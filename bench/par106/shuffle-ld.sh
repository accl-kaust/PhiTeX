#!/bin/bash
# The linker for layout.sh: the program linked as asked, and once more for each
# of SEEDS with its functions in another order, into $SHUFFLED.N.
clang "$@" || exit 1
a=("$@"); o=
for i in "${!a[@]}"; do [ "${a[$i]}" = -o ] && o=$((i + 1)); done
case $(basename "${a[$o]}") in phitex-[0-9a-f]*) ;; *) exit 0 ;; esac
case ${a[$o]} in *.so) exit 0 ;; esac
for s in $SEEDS; do b=("${a[@]}"); b[$o]=$SHUFFLED.$s; clang "${b[@]}" "-Wl,--shuffle-sections=$s" || exit 1; done
