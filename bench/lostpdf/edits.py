"""edits.py BIN DIR MAIN J REPS [DUMP]: one watch session; a paragraph
inserted in the middle of MAIN, a \\section inserted before one in the
middle, a definition of the preamble changed (the parameterless one used
most, a letter put before its text), each REPS times and taken back each
time. Prints each build's wall time. With DUMP (PHITEX_HINDSIGHT's file,
an evaluation appended a build) the evaluation of each edit's first time is
copied to DUMP.<edit>."""
import hashlib, json, os, re, subprocess, sys, time
binary, d, main, j, reps = sys.argv[1:5] + [int(sys.argv[5])]
dump = sys.argv[6] if len(sys.argv) > 6 else None
path = os.path.join(d, main)
src = open(path, encoding="latin-1").read()
b = src.index("\\begin{document}")
mid = b + (len(src) - b) // 2

def paragraph():
    # (between two paragraphs of plain text, the nearest to the middle)
    end = src.rindex("\\end{document}")
    ms = [m for m in re.finditer(r"(?<=[a-z]\.)\n[ \t]*\n(?=[A-Z][a-z]* [a-z])", src[b:end])
          if src.count("\\begin{verbatim}", b, b + m.start()) == src.count("\\end{verbatim}", b, b + m.start())]
    if not ms:
        sys.exit("no place for a paragraph")
    at = b + min(ms, key=lambda m: abs(b + m.start() - mid)).end()
    print("paragraph put in at line", src.count("\n", 0, at) + 1, flush=True)
    p = ("This paragraph was put in by the test of edits. It has a few plain sentences, "
         "enough of them for three or four lines of text, and nothing that any other part "
         "of the document reads. It ends here.\n\n")
    return src[:at] + p + src[at:]

def heading():
    ms = [m.start() for m in re.finditer(r"^\\section", src, re.M) if m.start() > b]
    at = min(ms, key=lambda x: abs(x - mid))
    return src[:at] + "\\section{A heading put in}\n\n" + src[at:]

def definition():
    best = None
    for m in re.finditer(r"^\\newcommand\*?\{?(\\[A-Za-z]+)\}?\{([^\n]+)\}[ \t]*$|^\\def(\\[A-Za-z]+/?)\{([^\n]+)\}[ \t]*$", src[:b], re.M):
        k = 1 if m.group(1) else 3
        n = len(re.findall(re.escape(m.group(k)) + r"(?![A-Za-z])", src[b:]))
        if best is None or n > best[0]:
            best = (n, m.start(k + 1))
    print("definition used", best[0], "times", flush=True)
    return src[:best[1]] + "x" + src[best[1]:]

edits = {"paragraph": paragraph(), "heading": heading(), "definition": definition()}
if os.environ.get("TAIL"):
    # (what is after \\end{document}: nothing of the output may change)
    edits = {"tail": src + src}
p = subprocess.Popen([binary, "watch", "--no-view", "--json", "-j", j, main], cwd=d, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(os.environ["ERR"], "ab") if "ERR" in os.environ else subprocess.DEVNULL)

def build():
    for l in p.stdout:
        try:
            e = json.loads(l)
        except ValueError:
            continue
        if e.get("event") == "build":
            return e
    sys.exit("the watch ended")

def md5(e):
    o = e.get("output")
    try:
        return hashlib.md5(open(os.path.join(d, o), "rb").read()).hexdigest()[:10]
    except (OSError, TypeError):
        return "none"

def save(t):
    if 'ERR' in os.environ: open(os.environ['ERR'],'ab').write(b'-- edit\n')
    open(path + ".new", "w", encoding="latin-1").write(t)
    t0 = time.monotonic()
    os.replace(path + ".new", path)
    e = build()
    return e, time.monotonic() - t0

e = build()
print(f"-j{j} clean {e.get('wall_ms')} ms ok {e.get('ok')} nodes {e.get('nodes_run')} pdf {md5(e)}", flush=True)
first = md5(e)
time.sleep(1.5)
size = os.path.getsize(dump) if dump else 0
edits = {k: v for k, v in edits.items() if k in os.environ.get("EDITS", "paragraph,heading,definition").split(",")}
for r in range(reps):
    for name, t in edits.items():
        e, w = save(t)
        time.sleep(1.5)
        print(f"-j{j} {name} {e.get('wall_ms')} ms (save to event {w*1e3:.0f}) ok {e.get('ok')} nodes {e.get('nodes_run')} pages {e.get('pages')} pdf {'as before' if md5(e) == first else 'changed'}", flush=True)
        if not e.get("ok"):
            print("  errors", json.dumps(e.get("errors"))[:600], flush=True)
        if dump:
            with open(dump, "rb") as f, open(f"{dump}.{name}", "wb") as o:
                f.seek(size)
                while x := f.read(1 << 24):
                    o.write(x)
        e, w = save(src)
        time.sleep(1.5)
        print(f"-j{j} {name}-back {e.get('wall_ms')} ms ok {e.get('ok')} pdf {'as before' if md5(e) == first else 'DIFFERS'}", flush=True)
        size = os.path.getsize(dump) if dump else 0
try:
    p.stdin.write(b"q\n")
    p.stdin.close()
except OSError:
    pass
p.wait(timeout=120)
