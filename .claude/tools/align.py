import sys,re
def cells(line):
    parts=re.split(r'(?<!\\)\|',line.strip())
    return [c.strip() for c in parts[1:-1]]
def align(block):
    rows=[cells(l) for l in block]
    n=len(rows[0])
    if any(len(r)!=n for r in rows): return block
    sep=rows[1]
    # A separator holds a dash between its colons, so a column is three wide where centered and two where not.
    w=[max(3 if sep[i].startswith(':') and sep[i].endswith(':') else 2,*(len(r[i]) for j,r in enumerate(rows) if j!=1)) for i in range(n)]
    out=[]
    for j,r in enumerate(rows):
        cs=[]
        for i,c in enumerate(r):
            center=sep[i].startswith(':') and sep[i].endswith(':')
            if j==1:
                cs.append(':'+'-'*(w[i]-2)+':' if center else ':'+'-'*(w[i]-1))
            elif center and i==0 and j>0 and re.fullmatch(r'\[\w+\]',c):
                cs.append(' '+c+' '*(w[i]-len(c)-1) if len(c)+3<=w[i] else c.ljust(w[i]))
            else:
                cs.append(c.center(w[i]) if center and j>0 and i>0 else c.ljust(w[i]))
        out.append('| '+' | '.join(cs)+' |')
    return out
for p in sys.argv[1:]:
    L=open(p).read().split('\n'); out=[]; i=0; fence=False
    while i<len(L):
        if L[i].startswith('```'): fence=not fence
        if not fence and L[i].startswith('|') and i+1<len(L) and re.match(r'^\|\s*:?-+',L[i+1]):
            j=i
            while j<len(L) and L[j].startswith('|'): j+=1
            out+=align(L[i:j]); i=j
        else: out.append(L[i]); i+=1
    open(p,'w').write('\n'.join(out))
