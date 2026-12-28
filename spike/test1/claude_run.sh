#!/bin/bash
# Throwaway spike. "vm": Claude outside, tools in the VM. "normal": Claude with its own tools on a local copy.
cd "$(dirname "$0")" || exit 1
HERE=$PWD; mode=$1; model=${2:-opus}
common=(-p --model "$model" --setting-sources "" --strict-mcp-config --no-session-persistence --output-format stream-json --verbose)
if [ "$mode" = vm ]; then
  : > results/claude-vm-tools.jsonl
  cd agent-home/work && claude "${common[@]}" --tools "" --mcp-config "$HERE/mcp.json" --allowedTools "mcp__vm" \
    < "$HERE/TASK.md" > "$HERE/results/claude-vm.jsonl" 2> "$HERE/results/claude-vm.err"
else
  dir=$HERE/agent-home/normal/shop
  [ -e "$dir" ] && { echo "$dir exists already"; exit 1; }
  mkdir -p "$(dirname "$dir")" && cp -R "$HERE/sample" "$dir" && cd "$dir" && git init -q -b main && git add -A \
    && git -c user.name=agent -c user.email=agent@robos.invalid commit -qm Initial \
    && git config user.name agent && git config user.email agent@robos.invalid
  sed "s#/work/shop#$dir#" "$HERE/TASK.md" | claude "${common[@]}" --permission-mode acceptEdits \
    --allowedTools "Bash(git *)" "Bash(python3 *)" "Bash(hostname)" "Bash(ls *)" "Bash(cat *)" \
    > "$HERE/results/claude-normal.jsonl" 2> "$HERE/results/claude-normal.err"
fi
