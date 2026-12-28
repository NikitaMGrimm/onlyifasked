#!/usr/bin/env bash
# A manual run, a new branch or an unavailable base always gets the full suite.
set -euo pipefail
code=true
if [[ -n "$BASE" ]] && git cat-file -e "$BASE^{commit}" 2>/dev/null; then
  if git diff --quiet --no-renames "$BASE" HEAD -- . ':(exclude,glob)*.md' ':!docs/' ':!assets/'; then
    code=false
  elif [[ $? != 1 ]]; then
    exit 1
  fi
fi
echo "code=$code" >> "$GITHUB_OUTPUT"
