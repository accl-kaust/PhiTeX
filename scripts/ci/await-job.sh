#!/bin/bash
# Wait for this run's job JOB to end (docs/ci.md, .github/workflows/
# gate.yml): a shard that runs a build job's store starts beside the
# build, not after it (no `needs`), pulls its image meanwhile (4-5 minutes
# for the -doc image), and then waits here for the store. Exits 0 once JOB
# succeeded (its store uploaded: the upload is one of its steps), 1 when it
# ended otherwise. The run's jobs read with the workflow's token
# (GH_TOKEN, `actions: read`), every POLL seconds (30: a gate's waiting
# shards ask about 150 times in all, well under the token's 1000 an hour).
# A rerun's: JOB's latest attempt (rerun with it, or the success before).
#
#   scripts/ci/await-job.sh JOB [POLL]
set -u
job=$1 poll=${2:-30}
api="repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/jobs?filter=all&per_page=100"
t0=$(date +%s)
while :; do
  # (status and conclusion of the job of that name, its latest attempt; a
  # failed read is asked again at the next poll, never taken for an end)
  if s=$(gh api --paginate "$api" --jq ".jobs[] | select(.name == \"$job\") | \"\(.run_attempt) \(.status) \(.conclusion)\"" 2>&1); then
    s=$(sort -n <<< "$s" | tail -1)
    s=${s#* }
    case $s in
      "completed success")
        echo "await-job: $job succeeded, $(( $(date +%s) - t0 )) s waited"
        exit 0 ;;
      completed*)
        echo "await-job: $job ended: ${s#completed }; nothing to run"
        exit 1 ;;
      "")
        # (not listed yet, as a job whose own needs are still running)
        if [ $(( $(date +%s) - t0 )) -ge 600 ]; then
          echo "await-job: no job $job in this run"
          exit 1
        fi ;;
    esac
  else
    echo "await-job: reading the run's jobs failed (asked again): $(head -c 300 <<< "$s")"
  fi
  sleep "$poll"
done
