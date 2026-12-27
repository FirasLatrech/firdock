# Part of e2e-mac-files.py, runs in a container: random reads and writes through several open files at once, compared with a model in memory.
import mmap, os, random, sys, time
root, secs, seed = sys.argv[1], float(sys.argv[2]), int(sys.argv[3]); os.makedirs(root, exist_ok=True); r=random.Random(seed)
names=[f"{root}/f{i}" for i in range(6)]; model={}; fds=[]; ops=0; end=time.time()+secs
class M:  # contents shared by every name and handle of one file
    def __init__(s): s.b=bytearray()
def data(n): return bytes(r.getrandbits(8) for _ in range(n)) if n<200 else bytes([r.getrandbits(8)])*n
def fail(what,*a): print("WRONG",what,"seed",seed,"op",ops,*a); sys.exit(1)
while time.time()<end:
    ops+=1; n=r.choice(names); op=r.choice(["create","open","open","read","read","read","pwrite","append","trunc","ftrunc","close","unlink","rename","stat","mmap","list","seek","fsync","chmod"])
    if op=="create": fd=os.open(n,os.O_CREAT|os.O_RDWR|(os.O_TRUNC if r.random()<.4 else 0),0o644); m=model.setdefault(n,M()); m.b=m.b if os.fstat(fd).st_size else bytearray(); fds.append((fd,m,True))
    elif op=="open" and n in model: fds.append((os.open(n,os.O_RDONLY),model[n],False))
    elif op=="read" and fds:
        fd,m,_=r.choice(fds); o=r.choice([0,0,r.randrange(len(m.b)+10)]); l=r.choice([100,5000,1<<20]); g=os.pread(fd,l,o)
        if g!=bytes(m.b[o:o+l]): fail("read",o,l,len(g),len(m.b))
    elif op=="read" and n in model:
        g=open(n,"rb").read()
        if g!=bytes(model[n].b): fail("read whole",len(g),len(model[n].b))
    elif op=="pwrite" and [f for f in fds if f[2]]:
        fd,m,_=r.choice([f for f in fds if f[2]]); o=r.randrange(len(m.b)+5000); d=data(r.choice([1,50,4096,9000])); os.pwrite(fd,d,o)
        if len(m.b)<o: m.b.extend(bytes(o-len(m.b)))
        m.b[o:o+len(d)]=d
    elif op=="append" and n in model: d=data(r.choice([1,100,5000])); fd=os.open(n,os.O_WRONLY|os.O_APPEND); os.write(fd,d); os.close(fd); model[n].b+=d
    elif op in("trunc","ftrunc") and n in model:
        l=r.choice([0,10,4096,r.randrange(20000)]); m=model[n]
        if op=="trunc": os.truncate(n,l)
        else: fd=os.open(n,os.O_RDWR); os.ftruncate(fd,l); os.close(fd)
        m.b=m.b[:l]+bytes(max(0,l-len(m.b)))
        for i,(fd,k,w) in enumerate(fds): pass
    elif op=="close" and fds: os.close(fds.pop(r.randrange(len(fds)))[0])
    elif op=="unlink" and n in model and r.random()<.4 : os.unlink(n); del model[n]; [os.close(f[0]) for f in fds if f[1] not in model.values()]; fds=[f for f in fds if f[1] in model.values()]
    elif op=="rename" and n in model:
        t=r.choice(names)
        if t!=n: os.rename(n,t); model[t]=model.pop(n); [os.close(f[0]) for f in fds if f[1] not in model.values()]; fds=[f for f in fds if f[1] in model.values()]
    elif op=="stat" and n in model:
        if os.stat(n).st_size!=len(model[n].b): fail("size",os.stat(n).st_size,len(model[n].b))
    elif op=="mmap" and n in model and model[n].b:
        fd=os.open(n,os.O_RDONLY); mm=mmap.mmap(fd,0,prot=mmap.PROT_READ); os.close(fd)
        if mm[:]!=bytes(model[n].b): fail("mmap",len(mm),len(model[n].b))
        mm.close()
    elif op=="list":
        if sorted(os.listdir(root))!=sorted(os.path.basename(x) for x in model): fail("list",sorted(os.listdir(root)),sorted(model))
    elif op=="seek" and n in model:
        fd=os.open(n,os.O_RDONLY); e=os.lseek(fd,0,os.SEEK_END); h=os.lseek(fd,0,os.SEEK_HOLE) if model[n].b else 0; os.close(fd)
        if e!=len(model[n].b): fail("seek end",e,len(model[n].b))
    elif op=="fsync" and fds: os.fsync(r.choice(fds)[0])
    elif op=="chmod" and n in model: os.chmod(n,r.choice([0o600,0o644,0o755]))
    if len(fds)>12: os.close(fds.pop(0)[0])
print("ok seed",seed,"ops",ops)
