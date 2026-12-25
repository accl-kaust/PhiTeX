#!/bin/bash
# gov.sh: how the node sets its cores' clocks.
{ lscpu | grep -i "model name\|mhz"; for f in scaling_driver scaling_governor energy_performance_preference scaling_min_freq scaling_max_freq; do echo "$f $(cat /sys/devices/system/cpu/cpu0/cpufreq/$f 2>&1)"; done; cat /sys/devices/system/cpu/cpuidle/current_driver /sys/devices/system/cpu/amd_pstate/status; uname -r; } 2>&1 | tee "$r/summary.txt"
