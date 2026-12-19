#!/usr/bin/env bash
set -euo pipefail

# A target job and its tier backend fail together; retry if every failed unit lacked a runner.
units=$(gh api "repos/$GH_REPO/actions/runs/$RUN_ID/attempts/$RUN_ATTEMPT/jobs?per_page=100" --paginate --jq '.jobs[]' \
  | jq -sr '[.[] | select(.name != "result" and (.conclusion | IN("success", "skipped", "neutral") | not))]
    | group_by(.name | sub(" tier backend$"; ""))
    | .[] | [(.[0].name | sub(" tier backend$"; "")), (.[].id | tostring)] | @tsv')
if [ -z "$units" ]; then
  echo "No job of attempt $RUN_ATTEMPT failed."
  exit 0
fi
while IFS=$'\t' read -r -a cols; do
  unit=${cols[0]}
  lacked_runner=false
  for job in "${cols[@]:1}"; do
    messages=$(gh api "repos/$GH_REPO/check-runs/$job/annotations" --jq '.[].message')
    if grep -qF "$NOT_ACQUIRED" <<<"$messages"; then
      lacked_runner=true
    elif ! grep -qE "$PARTNER_ENDED" <<<"$messages"; then
      echo "Job $unit ($job) did not fail for lack of a runner."
      exit 0
    fi
  done
  if [ "$lacked_runner" != true ]; then
    echo "Job $unit did not fail for lack of a runner."
    exit 0
  fi
done <<<"$units"

sleep $((60 << (RUN_ATTEMPT - 1)))
if [ "$(gh api "repos/$GH_REPO/actions/runs/$RUN_ID" --jq '.run_attempt')" != "$RUN_ATTEMPT" ]; then
  echo "Run $RUN_ID was rerun already."
  exit 0
fi
if [ "$EVENT" = pull_request ]; then
  pr_head=$(gh api -X GET "repos/$GH_REPO/pulls" -f state=open -f "head=${GH_REPO%%/*}:$HEAD_BRANCH" \
    --jq '.[0].head.sha // ""')
  if [ "$pr_head" != "$HEAD_SHA" ]; then
    echo "The PR of $HEAD_BRANCH is closed or has a newer commit."
    exit 0
  fi
fi
gh run rerun "$RUN_ID" --failed
