#!/usr/bin/env python3
"""tables.py TIMES DOC.json...: the note's tables (docs/note-hindsight.md)
from hindsight.py's --json outputs and run.sh's times.txt."""
import json
import statistics
import sys
from collections import defaultdict


def main():
    times = defaultdict(list)
    for line in open(sys.argv[1]):
        p = line.split()
        if p[0] == "rel":
            times[(p[1], p[2])].append(float(p[4]))
    docs = []
    for path in sys.argv[2:]:
        d = json.load(open(path))
        d["name"] = path.rsplit("/", 1)[-1].removesuffix(".json")
        docs.append(d)
    print("| doc | today -j1 | today -j8 | kept work | preamble commits | atomic -j8 / -j16 / -jinf | resume -j8 / -j16 / -jinf |")
    print("|---|---|---|---|---|---|---|")
    for d in docs:
        j1 = statistics.median(times.get((d["name"], "j1"), [0]))
        j8 = statistics.median(times.get((d["name"], "j8"), [0]))
        a = d["ideal"]["atomic"]
        r = d["ideal"]["resume"]
        pre = d.get("pre_commit_ms")
        print(f"| {d['name']} | {j1:.2f} s | {j8:.2f} s | {d['T1_ms']:.0f} ms | {pre:.0f} ms |" if pre else
              f"| {d['name']} | {j1:.2f} s | {j8:.2f} s | {d['T1_ms']:.0f} ms | - |", end="")
        print(f" {a['8']:.0f} / {a['16']:.0f} / {a['inf']:.0f} | {r['8']:.0f} / {r['16']:.0f} / {r['inf']:.0f} |")
    print()
    print("Guessers, every right guess of one guesser taken (resume, ms, -j8 / -jinf):")
    print()
    names = ["pre", "prev", "warm", "mode", "today", "done"]
    print("| doc | none | " + " | ".join(names) + " | speculate cold | speculate warm |")
    print("|---|" + "---|" * (len(names) + 3))
    for d in docs:
        r = d["ideal"]["resume"]
        row = [f"{r['8']:.0f} / {r['inf']:.0f}"]
        for g in names:
            x = d["all"].get(g)
            row.append(f"{x['8']:.0f} / {x['inf']:.0f}" if x else "-")
        for v in ("cold", "warm"):
            x = d["speculate"].get(v)
            row.append(f"{x['8']:.0f} / {x['inf']:.0f}" if x else "-")
        print(f"| {d['name']} | " + " | ".join(row) + " |")
    print()
    for d in docs:
        print(f"### {d['name']}")
        print()
        c = d["critical"]
        print(f"Critical path (resume, -jinf): {c['links']} links. By key (ms after waiting on it / links): " +
              ", ".join(f"`{k}` {v:.0f}/{n}" for k, v, n in c["by_key"][:10]) + ".")
        print()
        print("By class known at the start: " + ", ".join(f"{k} {v:.1f} ms" for k, v in sorted(d["class_free"].items(), key=lambda x: -x[1])) + ".")
        print()
        print("| key | reads | stalls | known at start saves | best guesser | hit | saves |")
        print("|---|---|---|---|---|---|---|")
        for b in d["blocking"][:10]:
            best = b["best"]
            g = b["guessers"].get(best) if best else None
            hit = f"{g[0]}/{g[1]}" if g else "-"
            sv = f"{g[2]:.1f} ms" if g else "-"
            # the best cold guesser too
            cold = {k: v for k, v in b["guessers"].items() if k != "warm"}
            cb = max(cold.items(), key=lambda x: (x[1][2], x[1][0] / max(x[1][1], 1))) if cold else None
            cs = f"; cold: {cb[0]} {cb[1][0]}/{cb[1][1]} {cb[1][2]:.1f} ms" if cb and cb[0] != best else ""
            print(f"| `{b['key'][:40]}` | {b['reads']} | {b['stalls']} | {b['saved_ms']:.1f} ms | {best}{cs} | {hit} | {sv} |")
        print()
        print("Rules (-j8 / -j16 / -jinf ms; wrong guesses, harmless):")
        print()
        for name, g, row in d["rules"]:
            print(f"- {name}: {row['8']:.0f} / {row['16']:.0f} / {row['inf']:.0f}; wrong {row['wrong']}, harmless {row['harmless']}")
        print()
        rc = d["rounds"]
        print(f"Rounds: first runs {rc['first_ms']:.0f} ms, reruns {rc['rerun_ms']:.0f} ms. By the class of the field that moved:")
        print()
        print("| class | roots (equal) | reruns | ms | by layer: runs, ms, cut off |")
        print("|---|---|---|---|---|")
        for k, c in sorted(rc["classes"].items(), key=lambda x: -x[1]["ms"]):
            lay = "; ".join(f"{op} {v[0]}, {v[1]:.0f}, {v[2]} (state {v[3]}, profile {v[4]})" for op, v in sorted(c["by_op"].items(), key=lambda x: -x[1][1]))
            print(f"| {k} | {c['roots']} ({c['root_same']}) | {c['runs']} | {c['ms']:.0f} | {lay} |")
        print()
        if d.get("refute_by_class"):
            print("Refuted reads at -j8 by class (reruns with equal products): " +
                  ", ".join(f"{k} {v[0]} ({100 * v[1] / max(v[0], 1):.0f}%)" for k, v in sorted(d["refute_by_class"].items(), key=lambda x: -x[1][0])) + ".")
            print()
        if d.get("early_by_op"):
            print("Could start after the preamble (>= 1 ms, at most 8 reads of values defined after it): " +
                  ", ".join(f"{k} {v[0]} nodes {v[1]:.0f} ms" for k, v in d["early_by_op"].items()) + ".")
            print()


if __name__ == "__main__":
    main()
