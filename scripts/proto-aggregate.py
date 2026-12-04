#!/usr/bin/env python3
import re,sys,statistics as st,os
rows={}
for l in open('/home/kill/Projects/sc-client/research/proto-results.txt'):
    if l.startswith('DONE'): continue
    name=l.split()[0]
    kv=dict(re.findall(r'(\w+)=("[^"]*"|\S+)',l))
    rows.setdefault(name,[]).append(kv)
T='/home/kill/Projects/sc-client/prototypes/target/release/'
bins={'iced':'proto-iced','slint':'proto-slint','gtk':'proto-gtk'}
def med(rs,k): return st.median(float(r[k]) for r in rs)
print('| config | n | start ms | RSS idle MB | RSS after scroll MB | PSS idle/scroll MB | CPU vis % | CPU hidden % | threads | DRI nodes | binary MB |')
print('|---|---|---|---|---|---|---|---|---|---|---|')
for n,rs in rows.items():
    b=os.path.getsize(T+bins[n.split('-')[0]])/1e6
    print(f"| {n} | {len(rs)} | {med(rs,'start_ms'):.0f} | {med(rs,'rss_idle_mb'):.0f} | {med(rs,'rss_scroll_mb'):.0f} | {med(rs,'pss_idle_mb'):.0f} / {med(rs,'pss_scroll_mb'):.0f} | {med(rs,'cpu_visible_pct'):.3f} | {med(rs,'cpu_hidden_pct'):.3f} | {med(rs,'threads'):.0f} | {rs[0]['dri'].strip(chr(34)) or '-'} | {b:.1f} |")
