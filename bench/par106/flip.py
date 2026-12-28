#!/usr/bin/env python3
"""Documents whose read-back files never settle: each must end as latexmk
ends it (its most runs of pdflatex, the last one's PDF), the same at every
-j, on starts, and after every edit in a watch.

    flip.py BINARY WORK OUT CORES N JS
"""
import collections
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import edits  # noqa: E402

HEAD = r"""\documentclass{article}
\pdftrailerid{}
\newcount\n
\def\was{0}
%s
\begin{document}
\tableofcontents
"""
# what is written is a function of what was read back: \was
SAVE = r"\makeatletter\protected@write\@auxout{}{\gdef\string\was{%s}}\makeatother" + "\n"
PAR = "Some words of a paragraph that fill a few lines of the page they stand on, number %d, with \\emph{an emphasis}, a formula $x_{%d}+y$ and more words after it, so that it breaks.\n\n"


def text(before, k, after):
    s = ""
    for i in range(before + after):
        if i == before:
            s += k
        if i % 12 == 0:
            s += "\\section{Section %d}\n" % i
        s += PAR % (i, i)
    return s + "\\end{document}\n"


DOCS = {
    # a mark pushed to the next page by its own page's number, and back
    "page": HEAD % "" + text(30, "\\ifodd\\was\\newpage\\fi\n" + SAVE % r"\thepage" + "\n", 60),
    # three states in turn: more paragraphs, then fewer
    "three": HEAD % "" + text(20, "\\n=\\was \\advance\\n1 \\ifnum\\n>2 \\n=0 \\fi\n\\ifnum\\was>0 \\vskip 200pt\\fi \\ifnum\\was>1 \\newpage\\fi\n" + SAVE % r"\number\n" + "The state is \\was.\n\n", 60),
    # never the same again
    "grows": HEAD % "" + text(20, "\\n=\\was \\advance\\n1\n" + SAVE % r"\number\n" + "It has been \\was.\\par\\vskip\\was0pt\n\n", 60),
    # a total read on every page's first lines
    "total": HEAD % "" + "\\ifodd\\was\\clearpage\\fi\n" + text(80, SAVE % r"\thepage", 0),
    # settles on its last run but one: no flip
    "ends": HEAD % "" + text(20, "\\n=\\was \\ifnum\\n<3 \\advance\\n1 \\fi\n" + SAVE % r"\number\n" + "It is \\was.\n\n", 40),
}


def edits_of(t):
    """The edits: a word before; the flip taken out, and put back; one more
    section before (all pages and the contents move)."""
    return {
        "first": t,
        "word": t.replace("number 3,", "number three,"),
        "more": t.replace("\\section{Section 12}", "\\section{A new one}\n" + PAR % (500, 1) * 9 + "\\section{Section 12}"),
        "cut": t.replace("\\gdef\\string\\was{", "\\gdef\\string\\other{"),
    }


def run(cmd, d, env, limit=120):
    try:
        p = subprocess.run(cmd, cwd=d, env=dict(os.environ, **env), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=limit)
        return p.returncode, p.stdout.decode("latin-1")
    except subprocess.TimeoutExpired as e:
        return "TIMEOUT", (e.stdout or b"").decode("latin-1")


def fresh(work, name, t):
    d = os.path.join(work, "one", name)
    subprocess.run(["rm", "-rf", os.path.join(work, "one")], check=True)
    os.makedirs(d)
    open(os.path.join(d, name + ".tex"), "w").write(t)
    return d


def latexmk(work, name, t):
    d = fresh(work, name, t)
    e, out = run(["latexmk", "-norc", "-pdf", "-interaction=nonstopmode", name + ".tex"], d, {})
    return e, edits.md5(f"{d}/{name}.pdf"), edits.md5(f"{d}/{name}.aux"), out.count("Run number")


def main():
    binary, work, out, cores, n, js = sys.argv[1:7]
    bad = 0
    for name, t in DOCS.items():
        texts = edits_of(t)
        want = {k: latexmk(work, name, x) for k, x in texts.items()}
        for k, w in want.items():
            print(f"{name} {k}: latexmk exit {w[0]}, pdf {w[1]} aux {w[2]}, {w[3]} runs", flush=True)

        def look(what, k, e, d):
            nonlocal bad
            got = (edits.md5(f"{d}/{name}.pdf"), edits.md5(f"{d}/{name}.aux"))
            ok = got == want[k][1:3] and (e is None or (e == 0) == (want[k][0] == 0))
            if not ok:
                bad += 1
                print(f"BAD {name} {k} {what}: exit {e}, pdf {got[0]} aux {got[1]}", flush=True)
                subprocess.run(["cp", f"{d}/{name}.pdf", f"{out}/{name}-{k}-{what.replace(' ', '_').replace('/', '_')}.pdf"], check=False)
            return ok

        for j in js.split():
            c = collections.Counter()
            for i in range(int(n)):
                for k, x in texts.items():
                    d = fresh(work, name, x)
                    env = {"PHITEX_CACHE_DIR": f"{work}/cc", "PHITEX_GRAPH": "0"}
                    s = f"{work}/starts-{name}-{k}"
                    for on in ("none", "starts"):
                        if on == "starts" and not os.path.exists(s):
                            continue
                        if on == "starts":
                            d = fresh(work, name, x)
                            env = dict(env, PHITEX_STARTS_IN=s)
                        else:
                            env["PHITEX_STARTS_OUT"] = s
                        e, o = run(["taskset", "-c", cores, binary, "build", "--exact-pdf", "--no-synctex", "-j", j, name + ".tex"], d, env)
                        env.pop("PHITEX_STARTS_OUT", None)
                        ok = look(f"-j{j} {on} build {i}", k, e, d)
                        c[on, ok] += 1
                        if not ok:
                            open(f"{out}/{name}-{k}-j{j}-{on}-{i}.txt", "w").write(o)
            print(f"{name} -j{j} clean: " + ", ".join(f"{a} {'same' if b else 'DIFFERENT'} {m}" for (a, b), m in sorted(c.items())), flush=True)
            # (a watch: every edit and back, twice; what a clean build gives)
            src = fresh(work, name, t)
            try:
                w = edits.Watch(binary, src, name + ".tex", f"{work}/we-{name}", int(j), cores, ["--exact-pdf", "--no-synctex"], {"PHITEX_CACHE_DIR": f"{work}/wc-{name}-{j}"}, f"{out}/{name}-watch-j{j}.err")
                time.sleep(1.5)
                m = 0
                m += look(f"-j{j} watch", "first", None, w.d)
                seq = ["word", "first", "cut", "first", "more", "cut", "more", "word", "first"] * 2
                for i, k in enumerate(seq):
                    w.save(texts[k])
                    time.sleep(1.0)
                    m += look(f"-j{j} watch edit {i} after {'first' if i == 0 else seq[i - 1]}", k, None, w.d)
                w.close()
                print(f"{name} -j{j} watch: {m} of {len(seq) + 1} same", flush=True)
            except BaseException as x:  # noqa: BLE001 (SystemExit too: a session that stopped)
                bad += 1
                print(f"BAD {name} -j{j} watch stopped: {type(x).__name__} {x}", flush=True)
    print("flip:", "all as latexmk" if bad == 0 else f"{bad} BAD", flush=True)
    sys.exit(bad != 0)


if __name__ == "__main__":
    main()
