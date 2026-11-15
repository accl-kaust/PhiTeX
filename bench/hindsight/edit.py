#!/usr/bin/env python3
"""edit.py FILE: one word edited in place in the middle of the document
body (the first ' the ' at or after the body's middle line becomes
' this '), the "previous build" of the hindsight oracle's warm guesses."""
import sys

p = sys.argv[1]
lines = open(p, encoding="utf-8", errors="surrogateescape").read().split("\n")
b = next((i for i, l in enumerate(lines) if "\\begin{document}" in l), 0)
e = next((i for i, l in enumerate(lines) if "\\end{document}" in l), len(lines))
for i in range(b + (e - b) // 2, e):
    if " the " in lines[i] and not lines[i].lstrip().startswith("%"):
        lines[i] = lines[i].replace(" the ", " this ", 1)
        print(f"{p}:{i + 1}")
        break
else:
    sys.exit(f"{p}: no line to edit")
open(p, "w", encoding="utf-8", errors="surrogateescape").write("\n".join(lines))
