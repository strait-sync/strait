# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

import re,sys,os,glob,collections
def slugs(path):
    seen=collections.Counter(); out=set(); fence=False
    for line in open(path):
        if line.startswith('```'): fence=not fence
        if fence: continue
        m=re.match(r'^(#{1,6})\s+(.*)',line)
        if not m: continue
        t=m.group(2).strip().lower()
        t=re.sub(r'[^\w\- ]','',t).replace(' ','-')
        s=t if seen[t]==0 else f"{t}-{seen[t]}"; seen[t]+=1; out.add(s)
    return out
bad=0
for f in sys.argv[1:] or sorted(glob.glob('docs/spec/*.md')+glob.glob('docs/adr/*.md')):
    base=os.path.dirname(f)
    for n,line in enumerate(open(f),1):
        for target in re.findall(r'\]\(([^)\s]+)\)',re.sub(r'`[^`]*`','',line)):
            if target.startswith('http') or target=='…': continue
            p,_,a=target.partition('#')
            full=os.path.normpath(os.path.join(base,p)) if p else f
            if not os.path.exists(full):
                print(f"{f}:{n} missing file {target}"); bad+=1
                continue
            if a and os.path.isfile(full) and a not in slugs(full):
                print(f"{f}:{n} bad anchor {target}"); bad+=1
print("anchor problems:",bad); sys.exit(1 if bad else 0)
