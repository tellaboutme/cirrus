#!/usr/bin/env bash
# Usage: [SHOT=file.png] [OUT=file.txt] [CPU_SECS=60] proto-measure.sh <command...>   (env vars before command via `env K=V cmd`)
# Launches the prototype with PROTO_AUTOSCROLL=1, measures start time, RSS/PSS, CPU idle/hidden, threads, GPU nodes.
set -u
CPU_SECS=${CPU_SECS:-60}
SCROLL_DELAY=${SCROLL_DELAY:-12}
if pgrep -x dota2 >/dev/null; then echo "dota2 running - abort"; exit 3; fi
TCK=$(getconf CLK_TCK)

tree() { local p=$1; echo "$p"; for c in $(pgrep -P "$p"); do tree "$c"; done; }
sum_cpu() { local t=0 p; for p in $(tree "$1"); do
  [ -r /proc/$p/stat ] && t=$((t + $(sed 's/^.*) //' /proc/$p/stat | awk '{print $12+$13+$14+$15}')))   # utime stime cutime cstime of the process (all threads)
  done; echo $t; }
sum_field() { local f=$1 t=0 p; shift; for p in $(tree "$1"); do
  v=$(awk -v f="$f" '$1==f":"{print $2}' /proc/$p/smaps_rollup 2>/dev/null); t=$((t + ${v:-0})); done; echo $t; }
sum_rss() { local t=0 p; for p in $(tree "$1"); do v=$(awk '/^VmRSS:/{print $2}' /proc/$p/status 2>/dev/null); t=$((t+${v:-0})); done; echo $t; }
sum_thr() { local t=0 p; for p in $(tree "$1"); do v=$(awk '/^Threads:/{print $2}' /proc/$p/status 2>/dev/null); t=$((t+${v:-0})); done; echo $t; }
mapped() { hyprctl clients -j | jq -e --argjson p "$1" '[.[]|select(.pid==$p and .mapped)]|length>0' >/dev/null; }
cpu_window() { # pid secs -> percent of one core
  local a b; a=$(sum_cpu "$1"); sleep "$2"; b=$(sum_cpu "$1")
  awk -v a="$a" -v b="$b" -v s="$2" -v t="$TCK" 'BEGIN{printf "%.3f", (b-a)/t/s*100}'; }

T0=$(date +%s%N)
PROTO_AUTOSCROLL=1 PROTO_SCROLL_DELAY=$SCROLL_DELAY "$@" >/tmp/proto-measure.log 2>&1 &
PID=$!
while ! mapped $PID; do
  kill -0 $PID 2>/dev/null || { echo "process died"; tail -5 /tmp/proto-measure.log; exit 1; }
  [ $(( ($(date +%s%N)-T0)/1000000 )) -gt 20000 ] && { echo "timeout waiting for window"; kill $PID; exit 1; }
  sleep 0.02
done
START_MS=$(( ($(date +%s%N)-T0)/1000000 ))
# own window only: float it at a fixed 1000x700 so every toolkit renders the same area
W="pid:$PID"
hyprctl dispatch "hl.dsp.window.float({ action = 'enable', window = '$W' })" >/dev/null
hyprctl dispatch "hl.dsp.window.resize({ x = 1000, y = 700, exact = true, window = '$W' })" >/dev/null
hyprctl dispatch "hl.dsp.window.move({ x = 100, y = 100, exact = true, window = '$W' })" >/dev/null

sleep 5
RSS_IDLE=$(sum_rss $PID); PSS_IDLE=$(sum_field Pss $PID)
THREADS=$(sum_thr $PID); NPROC=$(tree $PID | wc -l)
GEOM=$(hyprctl clients -j | jq -r --argjson p $PID '.[]|select(.pid==$p)|"\(.at[0]),\(.at[1]) \(.size[0])x\(.size[1])"' | head -1)
if [ -n "${SHOT:-}" ]; then grim -g "$GEOM" "$SHOT"; fi
FDS=$(for p in $(tree $PID); do ls -l /proc/$p/fd 2>/dev/null; done | grep -o 'renderD1[0-9]*' | sort -u | tr '\n' ' ')
VRAM=$(nvidia-smi pmon -c 1 2>/dev/null | awk -v p=$PID '$2==p{print "listed type="$3}' | head -1)
VRAM2=$(nvidia-smi --query-compute-apps=pid,used_memory --format=csv,noheader 2>/dev/null | grep -E "^$PID," )

# wait for autoscroll (starts at SCROLL_DELAY after launch, lasts ~10s)
NOW=$(( ($(date +%s%N)-T0)/1000000 )); W=$(( SCROLL_DELAY*1000 + 10000 + 3000 - NOW )); [ $W -gt 0 ] && sleep $(awk -v w=$W 'BEGIN{print w/1000}')
RSS_SCROLL=$(sum_rss $PID); PSS_SCROLL=$(sum_field Pss $PID)
THREADS_AFTER=$(sum_thr $PID)
sleep 3
CPU_VIS=$(cpu_window $PID $CPU_SECS)
RSS_END=$(sum_rss $PID)
hyprctl dispatch "hl.dsp.window.move({ workspace = 'special:protohide', follow = false, window = '$W' })" >/dev/null
sleep 3
HWS=$(hyprctl clients -j | jq -r --argjson p $PID '.[]|select(.pid==$p)|.workspace.name' | head -1)
CPU_HID=$(cpu_window $PID $CPU_SECS)
RSS_HID=$(sum_rss $PID)
kill $(tree $PID | tac) 2>/dev/null; sleep 0.5; kill -9 $PID 2>/dev/null; wait $PID 2>/dev/null

R="start_ms=$START_MS rss_idle_mb=$(awk -v x=$RSS_IDLE 'BEGIN{printf "%.1f",x/1024}') rss_scroll_mb=$(awk -v x=$RSS_SCROLL 'BEGIN{printf "%.1f",x/1024}') rss_end_mb=$(awk -v x=$RSS_END 'BEGIN{printf "%.1f",x/1024}') rss_hidden_mb=$(awk -v x=$RSS_HID 'BEGIN{printf "%.1f",x/1024}') pss_idle_mb=$(awk -v x=$PSS_IDLE 'BEGIN{printf "%.1f",x/1024}') pss_scroll_mb=$(awk -v x=$PSS_SCROLL 'BEGIN{printf "%.1f",x/1024}') cpu_visible_pct=$CPU_VIS cpu_hidden_pct=$CPU_HID threads=$THREADS threads_after=$THREADS_AFTER procs=$NPROC hidden_ws=$HWS geom=\"$GEOM\" dri=\"$FDS\" nvsmi=\"$VRAM $VRAM2\""
echo "$R"
[ -n "${OUT:-}" ] && echo "$R" >> "$OUT"
exit 0
