#!/usr/bin/env python3
"""What a viewer shows while documents flip: a watch of flip.py's documents
with a viewer connected, its pages kept as viewer/src/session.ts keeps them
(`page`, `withdrawn`, `settled`), against the pages of the PDF after each
build, and the fewest shown while one ran.

    flipview.py BINARY WORK OUT CORES JS
"""
import base64
import json
import os
import re
import select
import socket
import struct
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import flip  # noqa: E402


class View:
    """session.ts's `hashes`, over the watch's socket."""

    def __init__(self, url):
        host, path = re.match(r"http://([^/]+)(/.*)", url).groups()
        h, p = host.rsplit(":", 1)
        self.s = socket.create_connection((h.strip("[]"), int(p)))
        self.s.sendall(f"GET {path}ws HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {base64.b64encode(os.urandom(16)).decode()}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
        self.b = b""
        while b"\r\n\r\n" not in self.b:
            self.b += self.s.recv(4096)
        self.b = self.b.split(b"\r\n\r\n", 1)[1]
        self.hashes, self.laid, self.least, self.n, self.log = [], 0, None, 0, []
        self.lock = threading.Lock()
        self.ask()
        threading.Thread(target=self.loop, daemon=True).start()

    def send(self, t):
        b, m = t.encode(), os.urandom(4)
        n = bytes([0x80 | len(b)]) if len(b) < 126 else bytes([0xFE]) + struct.pack(">H", len(b))
        self.s.sendall(b"\x81" + n + m + bytes(x ^ m[i % 4] for i, x in enumerate(b)))

    def ask(self):
        self.n += 1
        self.send(json.dumps({"id": self.n, "op": "pages"}))

    def lay(self, hs, why):
        self.hashes = hs
        if hs:  # (none: the view keeps what it shows)
            self.laid = len(hs)
            self.least = self.laid if self.least is None else min(self.least, self.laid)
        self.log.append((round(time.monotonic(), 3), why, len(hs)))

    def need(self, n):
        while len(self.b) < n:
            x = self.s.recv(65536)
            if not x:
                raise EOFError
            self.b += x
        x, self.b = self.b[:n], self.b[n:]
        return x

    def loop(self):
        try:
            while True:
                op, n = self.need(2)
                n &= 127
                if n == 126:
                    n = struct.unpack(">H", self.need(2))[0]
                elif n == 127:
                    n = struct.unpack(">Q", self.need(8))[0]
                x = self.need(n)
                if op & 15 != 1:
                    continue
                v = json.loads(x)
                with self.lock:
                    e = v.get("event")
                    if e == "page":
                        hs = list(self.hashes)
                        hs += [""] * (max(v["k"] + 1, v.get("pages") or 0) - len(hs))
                        hs[v["k"]] = v["hash"]
                        self.lay(hs, f"page {v['k']}")
                    elif e in ("withdrawn", "settled"):
                        self.log.append((round(time.monotonic(), 3), e, v.get("pages")))
                        self.ask()
                    elif "id" in v and v.get("ok"):
                        self.lay(v["json"]["pages"], "asked")
        except (EOFError, OSError):
            pass


def pages(pdf):
    # (its objects written plain, `\\pdfobjcompresslevel=0`)
    try:
        return len(re.findall(rb"/Type\s*/Page\b(?!s)", open(pdf, "rb").read()))
    except OSError:
        return None


def main():
    binary, work, out, cores, js = sys.argv[1:6]
    bad = 0
    for name, t in flip.DOCS.items():
        t = t.replace("\\pdftrailerid{}", "\\pdftrailerid{}\\pdfobjcompresslevel=0", 1)
        t = t.replace("fill a few lines", "fill " + "quite " * 60 + "a few lines")  # (some 15 pages)
        texts = flip.edits_of(t)
        texts["none"] = t.replace("\\begin{document}", "\\begin{documen}")
        for j in js.split():
            src = flip.fresh(work, name, t)
            d = f"{work}/we-{name}"
            subprocess.run(["rm", "-rf", d, f"{work}/vc-{name}-{j}"], check=True)
            subprocess.run(["cp", "-a", src, d], check=True)
            env = dict(os.environ, PHITEX_CACHE_DIR=f"{work}/vc-{name}-{j}", XDG_RUNTIME_DIR=d)
            p = subprocess.Popen(["taskset", "-c", cores, binary, "watch", "--write", "--json", "--no-synctex", "-j", j, name + ".tex"], cwd=d, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(f"{out}/{name}-view-j{j}.err", "w"), env=env)
            evs = []

            def read(p=p, evs=evs):
                for line in p.stdout:
                    try:
                        evs.append(json.loads(line))
                    except ValueError:
                        pass

            threading.Thread(target=read, daemon=True).start()

            def until(f, evs=evs, p=p):
                end = time.monotonic() + 60
                while time.monotonic() < end and p.poll() is None:
                    x = [e for e in evs if f(e)]
                    if x:
                        return x[-1]
                    time.sleep(0.01)
                raise SystemExit("the watch stopped")

            try:
                v = View(until(lambda e: e.get("event") == "viewer")["url"])
                done = lambda: sum(e.get("event") in ("build", "failed") for e in evs)  # noqa: E731
                seq = ["first", "word", "more", "cut", "first", "none", "first", "word", "none", "cut", "more", "first", "cut", "word"] * 2
                shown = 0
                for i, k in enumerate(seq):
                    n = done()
                    if i:
                        with v.lock:
                            v.least = None
                            v.log.clear()
                        open(f"{d}/x.tmp", "w").write(texts[k])
                        os.replace(f"{d}/x.tmp", f"{d}/{name}.tex")
                    end = time.monotonic() + 30
                    while done() <= n and time.monotonic() < end and (i or not n):
                        time.sleep(0.01)
                    time.sleep(0.8)
                    has = pages(f"{d}/{name}.pdf")
                    with v.lock:
                        now, least, log = v.laid, v.least, list(v.log)
                    ok = now == has and (not i or least is None or least >= min(shown, has or 0))
                    if not ok:
                        bad += 1
                        print(f"BAD {name} -j{j} edit {i} {k}: the PDF {has} pages, shown {now} (before {shown}), the fewest while it ran {least}", flush=True)
                        json.dump(log, open(f"{out}/{name}-j{j}-{i}.json", "w"))
                    shown = now
                print(f"{name} -j{j}: {len(seq)} builds, the last {has} pages", flush=True)
                p.stdin.write(b"q\n")
                p.stdin.flush()
                p.wait(30)
            except BaseException as x:  # noqa: BLE001
                bad += 1
                print(f"BAD {name} -j{j}: {type(x).__name__} {x}", flush=True)
                p.kill()
    print("flipview:", "as the PDF" if bad == 0 else f"{bad} BAD", flush=True)


main()
