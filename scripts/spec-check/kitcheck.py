# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

import re,sys,glob
D='docs/spec/'
kit=open(D+'conformance-kit.md').read()
cases={}
for cid,grp in re.findall(r'\*\*(KIT-C\d+)\*\* \(([^)]*)\)',kit):
    ids=set()
    for part in grp.split(','):
        m=re.findall(r'([A-Z]+)-(\d+)',part)
        if ' to ' in part and len(m)==2 and m[0][0]==m[1][0]:
            ids.update(f'{m[0][0]}-{n}' for n in range(int(m[0][1]),int(m[1][1])+1))
        else: ids.update(f'{p}-{n}' for p,n in m)
    cases[cid]=ids
bad=0; n=0
for f in sorted(glob.glob(D+'*.md')):
    for ln,line in enumerate(open(f),1):
        for rid,rest in re.findall(r'^- \*\*([A-Z]+-\d+)\*\*: proven by the kit(.*)',line):
            n+=1
            m=re.match(r' \((KIT-C\d+(?:, KIT-C\d+)*)\):',rest)
            if not m: print(f"{f.split('/')[-1]}:{ln} {rid} names no KIT case"); bad+=1; continue
            for c in m.group(1).split(', '):
                if c not in cases: print(f"{f.split('/')[-1]}:{ln} {c} undefined"); bad+=1
                elif rid not in cases[c]: print(f"{f.split('/')[-1]}:{ln} {c} doesn't cite {rid}"); bad+=1
print(len(cases),"cases;",n,"kit-proven ids; problems:",bad); sys.exit(1 if bad else 0)
