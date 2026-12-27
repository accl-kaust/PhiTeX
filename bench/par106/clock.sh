#!/bin/bash
# clock.sh: what a core's clock does after a rest: the frequency governor,
# and one fixed loop timed over and over from the moment its core wakes.
S=$r/summary.txt
{ echo "node $(cat /etc/hostname), $(lscpu | sed -n 's/^Model name: *//p'), $(uname -r)"
c=$(taskset -pc $$ | sed 's/.*: //; s/[,-].*//')
for f in scaling_driver scaling_governor energy_performance_preference scaling_min_freq scaling_max_freq cpuinfo_transition_latency; do echo "$f $(cat /sys/devices/system/cpu/cpu$c/cpufreq/$f 2>/dev/null)"; done
echo "boost $(cat /sys/devices/system/cpu/cpufreq/boost 2>/dev/null)"
for s in /sys/devices/system/cpu/cpu$c/cpuidle/state*; do echo "$(cat $s/name) latency $(cat $s/latency) µs disabled $(cat $s/disable)"; done
python3 - $c <<'P'
import os, sys, time
os.sched_setaffinity(0, {int(sys.argv[1])})
def one():
    t = time.perf_counter_ns(); x = 0
    for i in range(20000): x += i * i & 7
    return (time.perf_counter_ns() - t) / 1e6
for _ in range(400): one()
base = sorted(one() for _ in range(200))[100]
print(f"warm loop {base:.3f} ms")
for rest in (0.001, 0.005, 0.02, 0.1, 0.4):
    rows = []
    for _ in range(20):
        for _ in range(60): one()
        time.sleep(rest); t0 = time.perf_counter_ns(); r = []
        while time.perf_counter_ns() - t0 < 60e6: r.append(((time.perf_counter_ns() - t0) / 1e6, one()))
        rows.append(r)
    out = []
    for a, b in ((0, 1), (1, 2), (2, 5), (5, 10), (10, 20), (20, 40), (40, 60)):
        v = sorted(x / base for r in rows for t, x in r if a <= t < b)
        out.append(f"{a}-{b} ms {v[len(v)//2]:.2f}x" if v else "")
    print(f"after a rest of {rest*1e3:.0f} ms:", ", ".join(out))
P
} 2>&1 | tee "$S"
