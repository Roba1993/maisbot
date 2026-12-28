#!/bin/bash
# Throwaway spike: check a VM's result with tests the agent never saw. Usage: score.sh <sandbox>
cd "$(dirname "$0")" || exit 1
msb cp hidden/check.py "$1:/tmp/check.py" >/dev/null 2>&1
msb exec -q -u agent -w /work/shop "$1" -- sh -c '
  echo "branch: $(git branch --show-current), commits: $(git rev-list --count HEAD), uncommitted: $(git status --porcelain | wc -l)"
  git diff --stat main robos/discounts 2>&1 | tail -6
  echo "own tests:"; python3 -m unittest discover -s tests -t . 2>&1 | tail -3
  echo "hidden tests:"; python3 -B /tmp/check.py 2>&1 | grep -E "^(FAIL|ERROR|Ran|OK|FAILED)"'
