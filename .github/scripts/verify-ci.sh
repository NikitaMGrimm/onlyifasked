#!/usr/bin/env bash
# Trusted publishing runs on push. Wait for the matching main CI run here,
# since a workflow_run trigger cannot authenticate to crates.io.
set -euo pipefail
while :; do
  state=$(gh run list --workflow ci.yml --event push --branch main --commit "$RELEASE_SHA" \
    --limit 1 --json headSha,status,conclusion \
    --jq '.[] | select(.headSha == env.RELEASE_SHA) | "\(.status) \(.conclusion)"')
  case "$state" in
    "completed success") exit 0 ;;
    completed*) echo "::error::CI ended with ${state#completed } on $RELEASE_SHA"; exit 1 ;;
  esac
  sleep 30
done
