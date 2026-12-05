#!/usr/bin/env bash
# runs all configurations twice (interleaved); results -> research/proto-results.txt
cd /home/kill/Projects/sc-client
T=prototypes/target/release; S=scripts/proto-measure.sh; OUTF=research/proto-results.txt; SC=research/proto-screens
declare -A CFG=(
 [iced-wgpu]="env ICED_BACKEND=wgpu $T/proto-iced"
 [iced-tiny-skia]="env ICED_BACKEND=tiny-skia $T/proto-iced"
 [slint-femtovg]="env SLINT_BACKEND=winit-femtovg $T/proto-slint"
 [slint-software]="env SLINT_BACKEND=winit-software $T/proto-slint"
 [gtk-gl]="env GSK_RENDERER=gl $T/proto-gtk"
 [gtk-vulkan]="env GSK_RENDERER=vulkan $T/proto-gtk"
 [gtk-cairo]="env GSK_RENDERER=cairo $T/proto-gtk"
)
# usage: proto-measure-all.sh [round:name ...]  (default: all configs, rounds 1 and 2)
ALL="iced-wgpu iced-tiny-skia slint-femtovg slint-software gtk-gl gtk-vulkan gtk-cairo"
JOBS=("$@"); if [ ${#JOBS[@]} -eq 0 ]; then for r in 1 2; do for n in $ALL; do JOBS+=("$r:$n"); done; done; fi
for job in "${JOBS[@]}"; do
 round=${job%%:*}; name=${job#*:}
 {
  while true; do
   while pgrep -x dota2 >/dev/null; do sleep 120; done
   r=$(SHOT=$SC/$name.png $S ${CFG[$name]}); rc=$?
   [ $rc -eq 3 ] && continue
   echo "$name round=$round $r" >> $OUTF; break
  done
 }
done
echo DONE >> $OUTF
