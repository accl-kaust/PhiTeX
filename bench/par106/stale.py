#!/usr/bin/env python3
"""Does the PDF on disk follow every edit of a watch? One session, the
sentence edit and its undoing over and over, the PDF's md5 after each.

    stale.py BIN SRC MAIN WORKDIR J ROUNDS TAG [reload]

With `reload` the session is left and begun again (its graph loaded) half
way. Prints the first build at which the PDF was not the text's.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import edits as E

binary, src, main, wd, j, rounds, tag = sys.argv[1:8]
reload = sys.argv[8:] == ["reload"]
rounds = int(rounds)
env = {"PHITEX_CACHE_DIR": f"{wd}/c-{tag}", "PHITEX_ROUND_ACCT": "1"}
bad = []
want = {}


def session(k0, n):
    w = E.Watch(binary, src, main, f"{wd}/d-{tag}", j, "0-1023", ["--exact-pdf"], env, f"{wd}/{tag}-{k0}.err")
    time.sleep(1.0)
    kinds = [("sentence", E.sentence), ("letter", E.letter), ("paragraph", E.paragraph)]

    def look(what, k):
        got = E.md5(w.pdf)
        if want.setdefault(what, got) != got:
            bad.append((k, what, got))

    look("first", k0)
    for k in range(k0, k0 + n):
        kind, fn = kinds[k % 3]
        w.save(E.edited(w.text, fn))
        time.sleep(0.5)
        look(kind, k)
        w.save(w.text)
        time.sleep(0.5)
        look("first", k)
    w.close()


if reload:
    session(0, rounds // 2)
    session(rounds // 2, rounds - rounds // 2)
else:
    session(0, rounds)
print(f"{tag} j{j} {'reload' if reload else 'one session'}: {rounds} rounds, wrong PDF {len(bad)} times, first {bad[:2]}; {want}", flush=True)
