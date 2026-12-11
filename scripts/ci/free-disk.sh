#!/bin/bash
# Room on a GitHub hosted runner for the CI image (docs/ci.md): the
# toolchains it carries that no job here uses, removed only when the root
# has less than NEED GB free (default 60). The gate's runners have a 145 GB
# root with over 80 GB free as they come, more than a job here fills (the
# df line each shard of scripts/ci/gate-gh.sh prints at its end); the
# removal took 1-3 minutes of every job. A smaller runner still gets it.
#
#   scripts/ci/free-disk.sh [NEED]
need=${1:-60}
avail=$(df -BG --output=avail / | tail -1 | tr -dc 0-9)
df -h / | tail -1
if [ "${avail:-0}" -ge "$need" ]; then
  echo "free-disk: ${avail} GB free, ${need} GB needed: nothing removed"
  exit 0
fi
sudo rm -rf /usr/share/dotnet /usr/local/lib/android /opt/ghc /usr/local/.ghcup /opt/hostedtoolcache/CodeQL /usr/local/share/boost
sudo docker image prune -af > /dev/null
df -h / | tail -1
