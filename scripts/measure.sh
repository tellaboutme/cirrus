#!/usr/bin/env bash
# Resource snapshot of running cirrus processes (cirrusd + cirrus UI).
# usage: scripts/measure.sh [seconds=60] [label]   -> prints a markdown row; append to docs/perf.md yourself
set -u
SECS=${1:-60}; LABEL=${2:-}
pgrep -x dota2 >/dev/null && { echo "dota2 is running — not measuring"; exit 3; }
TCK=$(getconf CLK_TCK)
pids() { pgrep -x cirrusd; pgrep -x cirrus; }
cpu() { local t=0; for p in $(pids); do [ -r /proc/$p/stat ] && t=$((t + $(sed 's/^.*) //' /proc/$p/stat | awk '{print $12+$13}'))); done; echo $t; }
kb() { local t=0; for p in $(pids); do v=$(awk -v f="$1" '$1==f":"{print $2}' /proc/$p/${2:-status} 2>/dev/null); t=$((t+${v:-0})); done; echo $t; }
[ -z "$(pids)" ] && { echo "no cirrus processes"; exit 1; }
ctx() { cat $(for p in $(pids); do echo /proc/$p/task/*/status; done) 2>/dev/null | awk '/ctxt_switches/{s+=$2}END{print s+0}'; }
a=$(cpu); w0=$(ctx); sleep "$SECS"; b=$(cpu); w1=$(ctx)
cpu_pct=$(awk -v a=$a -v b=$b -v s=$SECS -v t=$TCK 'BEGIN{printf "%.2f",(b-a)/t/s*100}')
wake=$(awk -v a=$w0 -v b=$w1 -v s=$SECS 'BEGIN{printf "%.1f",(b-a)/s}')
rss=$(( $(kb VmRSS) / 1024 )); pss=$(( $(kb Pss smaps_rollup) / 1024 )); thr=$(kb Threads)
dri=$(for p in $(pids); do ls -l /proc/$p/fd 2>/dev/null | grep -o 'renderD12[0-9]'; done | sort -u | tr '\n' ' ')
procs=$(for p in $(pids); do cat /proc/$p/comm; done | tr '\n' '+' | sed 's/+$//')
cache=$(du -sm "${XDG_CACHE_HOME:-$HOME/.cache}/cirrus" 2>/dev/null | cut -f1)
echo "| $(date +%F) | $LABEL | $procs | ${rss} | ${pss} | ${cpu_pct} | ${wake} | ${thr} | ${dri:-—} | ${cache:-0} |"
