#!/usr/bin/env python3
"""A document in one file and in files its main one \\inputs, the same edits
at the same words of both: is an edit in an included file as fast?

    included.py DIR MAIN OUT ID ENGINE...

A main file that inputs files in its body is the split form as it is, the one
file made by putting them in; one that inputs none is cut at its \\section
lines into three. OUT/ID-one and OUT/ID-split are made, and their entries
printed as where.py's list has them.
"""
import json, os, re, shutil, sys

WORD = re.compile(r" ([a-z]{5,9})[ .,]")
MORE = " This sentence was added to make the paragraph longer, so that its lines and perhaps the page break after it move."
PARA = "A paragraph was added here with a few sentences of its own. " * 4
IN = re.compile(r"^[ \t]*\\input\s*\{([^}]*)\}[ \t]*$")


def rd(p):
    return open(p, encoding="latin-1").read()


def wr(p, t):
    open(p, "w", encoding="latin-1").write(t)


def main():
    d, main_, out, name, *engines = sys.argv[1:]
    ls = rd(f"{d}/{main_}").split("\n")
    b = next(i for i, l in enumerate(ls) if l.startswith("\\begin{document}"))
    path = lambda x: x if os.path.exists(f"{d}/{x}") else x + ".tex"
    ins = [(i, path(m[1])) for i, l in enumerate(ls) if i > b and (m := IN.match(l)) and os.path.exists(f"{d}/{path(m[1])}")]
    one, split = f"{out}/{name}-one", f"{out}/{name}-split"
    for x in (one, split):
        shutil.rmtree(x, ignore_errors=True)
        shutil.copytree(d, x)
    if not ins:
        # (cut before three \section lines, up to the bibliography's)
        end = next((i for i, l in enumerate(ls) if i > b and l.startswith(("\\bibliographystyle", "\\appendix", "\\end{document}"))), len(ls))
        ss = [i for i in range(b, end) if ls[i].startswith("\\section")]
        cut = [ss[0], ss[len(ss) // 3], ss[2 * len(ss) // 3], end]
        new = ls[: cut[0]]
        for k in range(3):
            wr(f"{split}/part{k}.tex", "\n".join(ls[cut[k] : cut[k + 1]]) + "\n")
            ins.append((len(new), f"part{k}.tex"))
            new.append(f"\\input{{part{k}}}")
        ls = new + ls[end:]
        wr(f"{split}/{main_}", "\n".join(ls))
    # the one file: each input's lines in its place
    flat, at = [], {}
    for i, l in enumerate(ls):
        f = dict(ins).get(i)
        if f:
            at[f] = len(flat)
            flat += rd(f"{split}/{f}").removesuffix("\n").split("\n")
        else:
            flat.append(l)
    wr(f"{one}/{main_}", "\n".join(flat))
    # each of the files with text to edit, in its middle
    # (a line that begins as text, its word before any command or math)
    head = lambda x: re.split(r"[\\{}$%&~]", x)[0]
    ok = lambda x: x[:1].isalpha() and WORD.search(head(x))
    es, n = [], []
    for k, (_, f) in enumerate(ins):
        t = rd(f"{split}/{f}").split("\n")
        at_ = [i for i in range(1, len(t)) if ok(t[i])]
        ps = [i for i in at_ if not t[i - 1].strip()]
        if not at_:
            continue
        near = lambda xs: min(xs, key=lambda i: abs(i - len(t) // 2))
        i = near(at_)
        w = WORD.search(head(t[i]))[1]
        n.append(k + 1)
        es += [dict(name=f"{k+1}:letter", file=f, line=i + 1, old=w, new=("a" if w[0] != "a" else "e") + w[1:]), dict(name=f"{k+1}:sentence", file=f, line=i + 1, old=w, new=w + MORE)]
        if ps:
            p = near(ps)
            first = t[p].split(" ")[0] + " "
            es.append(dict(name=f"{k+1}:paragraph", file=f, line=p + 1, old=first, new=PARA + "\n\n" + first))
    print(f"{name}: {len(ins)} files, edits in numbers {n}", file=sys.stderr)
    r = []
    for e in engines:
        r.append(dict(id=f"{name}-split-{e}", dir=f"{name}-split", main=main_, engine=e, edits=es))
        r.append(dict(id=f"{name}-one-{e}", dir=f"{name}-one", main=main_, engine=e, edits=[dict(x, file=main_, line=x["line"] + at[x["file"]]) for x in es]))
    json.dump(r, open(f"{out}/{name}.json", "w"))


main()
