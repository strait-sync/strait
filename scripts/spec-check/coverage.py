# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

import re,sys
FILES={'engine.md':'ENG','sync-state.md':'ST','neutralisation.md':'NEU','git-transport.md':'GIT','github-source.md':'GH','gitlab-destination.md':'GL','forgejo-destination.md':'FJ','protocol-and-sdk.md':'PROTO','cli-and-configuration.md':'CLI','conformance-kit.md':'KIT'}
def check(path,pre):
  s=open(path).read()
  req=re.findall(rf'^- \*\*({pre}-\d+)\.',s,re.M)
  acc=s.split('## Acceptance',1)[1]
  cov=set()
  for grp in re.findall(rf'\*\*{pre}-A\d+\*\* \(([^)]*)\)',acc):
      for part in grp.split(','):
          m=re.findall(rf'{pre}-(\d+)',part)
          if ' to ' in part and len(m)==2: cov.update(range(int(m[0]),int(m[1])+1))
          else: cov.update(int(x) for x in m)
  kit=set(int(x) for x in re.findall(rf'{pre}-(\d+)[^\n]*proven by the kit',acc))
  miss=[r for r in req if int(r.split('-')[1]) not in cov|kit]
  print(f"{path}: {len(req)} requirements; uncovered:",miss or "none")
  return len(miss)

if len(sys.argv)==3: bad=check(sys.argv[1],sys.argv[2])
else: bad=sum(check('docs/spec/'+f,p) for f,p in FILES.items())
print("uncovered requirements:",bad); sys.exit(1 if bad else 0)
