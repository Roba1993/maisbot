#!/bin/bash
# Throwaway spike, round 2: one Claude run. Usage: run2.sh vm|normal <n>
cd "$(dirname "$0")" || exit 1
HERE=$PWD; mode=$1; n=$2; out=$HERE/results/r2-$mode-$n
common=(-p --model opus --setting-sources "" --strict-mcp-config --no-session-persistence --output-format stream-json --verbose)
if [ "$mode" = vm ]; then
  : > "$out-tools.jsonl"
  cfg="{\"mcpServers\":{\"vm\":{\"command\":\"python3\",\"args\":[\"$HERE/vm_tools.py\",\"robos-t2-c$n\",\"$out-tools.jsonl\",\"/work/lib\"]}}}"
  cd agent-home/work && claude "${common[@]}" --tools "" --mcp-config "$cfg" --allowedTools mcp__vm < "$HERE/TASK2.md" > "$out.jsonl" 2> "$out.err"
else
  dir=$HERE/agent-home/r2-$n/lib; [ -e "$dir" ] && exit 1
  mkdir -p "$(dirname "$dir")" && cp -R sample2 "$dir" && cd "$dir" && git init -q -b main && git config user.name agent && git config user.email agent@robos.invalid && git add -A && git commit -qm Initial
  sed "s#/work/lib#$dir#" "$HERE/TASK2.md" | claude "${common[@]}" --permission-mode acceptEdits --allowedTools "Bash(git *)" "Bash(python3 *)" "Bash(ls *)" "Bash(cat *)" "Bash(grep *)" "Bash(sed *)" "Bash(find *)" "Bash(cd *)" "Bash(head *)" "Bash(tail *)" "Bash(wc *)" > "$out.jsonl" 2> "$out.err"
fi
