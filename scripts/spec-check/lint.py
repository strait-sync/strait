# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

import re,sys,glob
files=sorted(glob.glob('docs/spec/*.md'))
P=r'(?:SCOPE|ENG|ST|GIT|GH|GL|FJ|PROTO|CLI|KIT|NEU)'
defined=set()
for f in files:
    t=open(f).read()
    defined|=set(re.findall(rf'\*\*({P}-[AC]?\d+)[.*]',t))
    defined|=set(re.findall(rf'^\| ({P}-\d+) \|',t,re.M))
bad=0
for f in files:
    for n,line in enumerate(open(f),1):
        plain=re.sub(r'`[^`]*`','',line)
        for i in re.findall(rf'\b({P}-[AC]?\d+)\b',plain):
            if i not in defined: print(f"{f.split('/')[-1]}:{n} undefined id {i}"); bad+=1
        if '…' in plain or 'TODO' in plain: print(f"{f.split('/')[-1]}:{n} ellipsis or TODO outside code"); bad+=1
print("lint problems:",bad); sys.exit(1 if bad else 0)
