#!/usr/bin/env python3
"""Mac folders in containers: is what they see always what's there, and do file watchers hear of changes?

Needs a running VM. Set FIRDOCK_HOME to test a private one. SECONDS (60) is how long the random part runs, and
SEED repeats one."""
import http.client, json, os, random, shutil, socket, subprocess, sys, tempfile, time, urllib.parse

home = os.environ.get("FIRDOCK_HOME", os.path.expanduser("~/.firdock-dev"))
sock = home + "/run/docker.sock"
env = dict(os.environ, DOCKER_HOST="unix://" + sock)
env.pop("DOCKER_CONTEXT", None)
PYTHON = "python:3.13-alpine"
seconds, seed = float(os.environ.get("SECONDS", 60)), int(os.environ.get("SEED", random.randrange(10**6)))
base = os.path.realpath(tempfile.mkdtemp(prefix="firdock-files.", dir="/tmp"))
failed = passed = 0

def check(name, got, want=True):
    global failed, passed
    ok = got in want if isinstance(want, tuple) else got == want
    failed, passed = failed + (not ok), passed + ok
    print(("ok   " if ok else "FAIL ") + name + ("" if ok else f": got {str(got)[:300]}, want {str(want)[:300]}"), flush=True)

def docker(*a):
    return subprocess.run(["docker", *a], env=env, capture_output=True, text=True)

def folder(name):
    os.makedirs(f"{base}/{name}")
    return f"{base}/{name}"

def write(path, data):
    with open(path, "w") as f:
        f.write(data)

class Inside:
    """Python in a container, answering one JSON line per line it's sent."""
    def __init__(self, code, *args):
        head = "import sys,os,json,mmap\n" + code + "\nfor l in sys.stdin:\n    try: r=do(*json.loads(l))\n" \
               "    except OSError as e: r='error '+os.strerror(e.errno)\n    print(json.dumps(r),flush=True)\n"
        self.p = subprocess.Popen(["docker", "run", "-i", "--rm", *args, PYTHON, "python", "-u", "-c", head], env=env,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
    def __call__(self, *c):
        self.p.stdin.write(json.dumps(c) + "\n")
        self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())
    def close(self):
        self.p.stdin.close()
        self.p.wait()

SERVER = r'''
import http.server, os, json, urllib.parse
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"; wbufsize = -1
    def log_message(s, *a): pass
    def do_GET(s):
        p, out = "/w" + urllib.parse.unquote(s.path), {}
        for k, f in (("stat", lambda: [os.stat(p).st_size, os.stat(p).st_mode & 0o777]), ("data", lambda: open(p).read()), ("list", lambda: sorted(os.listdir(os.path.dirname(p))))):
            try: out[k] = f()
            except OSError: out[k] = None
        b = json.dumps(out).encode()
        s.send_response(200); s.send_header("Content-Length", str(len(b))); s.end_headers(); s.wfile.write(b)
http.server.ThreadingHTTPServer(("", 8000), H).serve_forever()
'''

def changes():
    """Changes files in every way a Mac user or tool might, and compares what a container sees with what's there: at
    once through a new connection or the Docker API, or a moment later through a connection that was open before."""
    root, out, rnd = folder("changes"), folder("outside"), random.Random(seed)
    os.makedirs(root + "/a/b"), os.makedirs(root + "/c")
    name = "e2e-files-web"
    docker("rm", "-f", name, name + "2")
    r = docker("run", "-d", "--name", name, "-p", "127.0.0.1::8000", "-v", root + ":/w", PYTHON, "python", "-c", SERVER)
    # Another container has a volume on a folder in the middle.
    docker("run", "-d", "--name", name + "2", "-v", root + ":/w", "-v", "/w/a/b", "alpine:3.23", "sleep", "3600")
    port = docker("port", name, "8000").stdout.split("\n")[0].rsplit(":", 1)
    if len(port) != 2:
        return check("a container with a Mac folder starts", r.stderr, "")
    port = int(port[1])
    def ask(c, path):
        c.request("GET", "/" + urllib.parse.quote(path))
        return json.loads(c.getresponse().read())
    def connect():
        return http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    for _ in range(100):
        try:
            ask(connect(), "x")
            break
        except (OSError, http.client.HTTPException):
            time.sleep(.1)
    kept = connect()
    def api(path, body):
        c = http.client.HTTPConnection("docker")
        c.sock = socket.socket(socket.AF_UNIX)
        c.sock.connect(sock)
        c.request("POST", path, json.dumps(body), {"Content-Type": "application/json"})
        data = c.getresponse().read()
        c.close()
        return data
    def by_exec(path):
        code = SERVER[SERVER.index("        p, out"):SERVER.index("        b = json")].replace("        ", "", 1).replace("\n        ", "\n").replace('urllib.parse.unquote(s.path)', '"/" + sys.argv[1]')
        e = json.loads(api(f"/containers/{name}/exec", {"AttachStdout": True, "Tty": True, "Cmd": ["python", "-c", "import os,sys,json\n" + code + "\nprint(json.dumps(out))", path]}))
        return json.loads(api(f"/exec/{e['Id']}/start", {"Detach": False, "Tty": True}))
    def by_new(path):
        c = connect()
        got = ask(c, path)
        c.close()
        return got
    def real(path):
        p, o = f"{root}/{path}", {}
        def read():
            with open(p) as f:
                return f.read()
        for k, f in (("stat", lambda: [os.stat(p).st_size, os.stat(p).st_mode & 0o777]), ("data", read), ("list", lambda: sorted(os.listdir(os.path.dirname(p))))):
            try:
                o[k] = f()
            except OSError:
                o[k] = None
        return o
    def respelled(path):  # Mac folders ignore case, and how an accent is composed.
        d, _, f = path.rpartition("/")
        f = f.replace("\u00e9", "e\u0301") if "\u00e9" in f and rnd.random() < .5 else f.swapcase()
        return (d + "/" if d else "") + f
    names = ["a/x", "a/b/y", "c/z", "top", "a/b/Case.js", "c/Caf\u00e9.txt"] + [f"a/b/n{i}" for i in range(5)]
    ways = {"at once, new connection": by_new, "at once, docker exec": by_exec, "a moment later": lambda p: ask(kept, p)}
    looks, wrong, k, end = dict.fromkeys(ways, 0), [], 0, time.time() + seconds
    while time.time() < end:
        k += 1
        path = rnd.choice(names)
        p, here = f"{root}/{path}", os.path.exists(f"{root}/{path}")
        seen = path if rnd.random() < .75 else respelled(path)
        act = rnd.choice("write rename append chmod delete swap same away link miss outin mkdir".split())
        if rnd.random() < .6:
            ask(kept, seen)  # So something is cached that can be out of date.
        if act == "write":
            write(p, f"{k}" * rnd.choice([1, 1, 40, 3000]))
        elif act == "rename":
            write(p + ".tmp", f"r{k}"), os.rename(p + ".tmp", p)
        elif act == "append":
            with open(p, "a") as f:
                f.write(f"+{k}")
        elif act == "same" and here:  # as many bytes, others
            write(p, "".join(chr(48 + (ord(c) + 1) % 10) for c in open(p).read()))
        elif act == "chmod" and here:
            os.chmod(p, rnd.choice([0o600, 0o644, 0o755]))
        elif act == "delete" and here:
            os.unlink(p)
        elif act == "swap":  # another folder takes the place of this one
            t = out + "/new"
            os.makedirs(t + "/b"), write(t + "/x", f"swap{k}")
            os.rename(root + "/a", out + "/old"), os.rename(t, root + "/a"), shutil.rmtree(out + "/old")
        elif act == "away":  # moved out, changed where nobody watches, moved back
            d = rnd.choice("ac")
            os.rename(f"{root}/{d}", f"{out}/{d}")
            rnd.random() < .5 and ask(kept, seen)
            for q, _, files in os.walk(f"{out}/{d}"):
                for f in files:
                    with open(f"{q}/{f}", "a") as h:
                        h.write(f"!{k}")
            os.rename(f"{out}/{d}", f"{root}/{d}")
        elif act == "outin" and here:
            os.rename(p, out + "/f")
            rnd.random() < .5 and ask(kept, seen)
            os.rename(out + "/f", p)
        elif act == "link" and here:  # changed through a name outside the folder
            l = out + "/hard"
            os.path.exists(l) and os.unlink(l)
            os.link(p, l), time.sleep(.05), ask(kept, seen)
            with open(l, "a") as f:
                f.write(f"L{k}")
        elif act in ("miss", "mkdir"):  # looked for before it's there, or while it's a folder
            here and os.unlink(p)
            act == "mkdir" and os.makedirs(p)
            time.sleep(.03), ask(kept, seen)
            act == "mkdir" and os.rmdir(p)
            write(p, f"m{k}")
        way = rnd.choice([*ways, "at once, new connection"])
        if way == "a moment later":
            time.sleep(1.2 if act == "link" else .1)
        want, got = real(seen), ways[way](seen)
        looks[way] += 1
        if got != want:
            wrong.append((k, way, act, seen, {x: (str(got[x])[:80], str(want[x])[:80]) for x in want if got[x] != want[x]}))
    kept.close()
    docker("rm", "-f", "-v", name, name + "2")
    print(f"     {sum(looks.values())} looks after random changes, seed {seed}")
    for way in ways:
        check(f"nothing out of date: {way}", [w for w in wrong if w[1] == way][:3], [])

def held():
    """Files that change on the Mac while a container has them open."""
    root = folder("held")
    c = Inside('''
F, M = {}, {}
def do(op, *a):
    if op == "open": F[a[0]] = os.open("/w/" + a[0], os.O_RDONLY)
    elif op == "read": return os.pread(F[a[0]], 1 << 21, 0).decode()
    elif op == "size": return os.fstat(F[a[0]]).st_size
    elif op == "map": M[a[0]] = mmap.mmap(F[a[0]], 0, prot=mmap.PROT_READ)
    elif op == "mapped": return M[a[0]][:].decode()
    elif op == "cat": return open("/w/" + a[0]).read()
    elif op == "list": return sorted(os.listdir(F[a[0]] if a[0] in F else "/w/" + a[0]))
    elif op == "close": os.close(F.pop(a[0]))
''', "-v", root + ":/w")
    old, new, gone = "old " * 2000, "new!" * 2500, "error No such file or directory"
    def cached(name, data):
        write(f"{root}/{name}", data)
        time.sleep(.1)
        c("cat", name), c("cat", name), c("open", name)
    def replace(name, data):
        write(f"{root}/{name}.tmp", data), os.rename(f"{root}/{name}.tmp", f"{root}/{name}"), time.sleep(.1)
    c("list", ""), time.sleep(1)
    cached("a", old), replace("a", new)
    check("replaced while open: the handle keeps the old file", c("read", "a"), old)
    check("replaced while open: the name has the new one", c("cat", "a"), new)
    cached("b", old), os.unlink(root + "/b"), time.sleep(.1)
    check("deleted while open: still readable", c("read", "b"), old)
    check("deleted while open: the name is gone", c("cat", "b"), gone)
    cached("c", old), write(root + "/c", new), time.sleep(.1)
    check("edited while open: the handle shows it", c("read", "c"), new)
    check("edited while open: its size too", c("size", "c"), len(new))
    cached("d", old), c("map", "d"), replace("d", new)
    check("replaced while mapped: the mapping keeps the old file", c("mapped", "d"), old)
    cached("e", old)
    st = os.stat(root + "/e")
    write(root + "/e", old.upper()), os.utime(root + "/e", ns=(st.st_atime_ns, st.st_mtime_ns)), time.sleep(.1)
    check("edited with its size and time put back", c("cat", "e"), old.upper())
    os.makedirs(root + "/dir"), write(root + "/dir/x", ""), time.sleep(.1)
    c("list", "dir"), c("open", "dir"), write(root + "/dir/y", ""), time.sleep(.1)
    check("a folder that was open lists a new file", c("list", "dir"), ["x", "y"])
    shutil.rmtree(root + "/dir"), time.sleep(.1)
    check("a folder that was deleted while open is empty", c("list", "dir"), ([], gone, "error Stale file handle"))
    c.close()

def written():
    """Files that a program on the Mac keeps open and writes to. macOS reports those writes only when it closes them."""
    root = folder("written")
    old = open(root + "/old.log", "w", buffering=1)  # open since before there was a container
    old.write("0\n")
    c = Inside('''
def do(op, name): return open("/w/" + name).read() if op == "cat" else os.stat("/w/" + name).st_size
''', "-v", root + ":/w")
    c("cat", "old.log"), time.sleep(1.5)
    def follows(name, f):
        late = 0
        for i in range(40):
            c("cat", name), c("size", name), time.sleep(.02 * (i % 4))
            f.write(f"{i}\n"), time.sleep(.06)
            with open(root + "/" + name) as now:
                late += c("cat", name) != now.read()
        return late
    check("a log that a Mac program has had open for long", follows("old.log", old), 0)
    new = open(root + "/new.log", "w", buffering=1)
    new.write("0\n"), time.sleep(1.3)
    check("a log that it has just created", follows("new.log", new), 0)
    p = subprocess.Popen(["docker", "run", "--rm", "--init", "--name", "e2e-files-tail", "-v", root + ":/w", "debian:stable-slim", "tail", "-n0", "-F", "/w/old.log"], env=env, stdout=subprocess.PIPE, text=True)
    time.sleep(2)
    old.write("seen by tail\n"), time.sleep(1.5)
    os.set_blocking(p.stdout.fileno(), False)
    check("tail -F in a container shows a new line", (p.stdout.read() or "").strip(), "seen by tail")
    docker("rm", "-f", "e2e-files-tail")
    c.close()

def watchers():
    """The events a watcher hears for changes on the Mac, as Linux raises them for its own."""
    root = folder("watched")
    write(root + "/file", "0")
    code = r'''
import ctypes, os, struct
L = ctypes.CDLL(None); fd = L.inotify_init1(0); w = {}
N = {2: "MODIFY", 4: "ATTRIB", 8: "CLOSE_WRITE", 0x40: "MOVED_FROM", 0x80: "MOVED_TO", 0x100: "CREATE", 0x200: "DELETE", 0x400: "DELETE_SELF", 0x800: "MOVE_SELF"}
cookies = {}
def add(p): w[L.inotify_add_watch(fd, p.encode(), sum(N))] = p
add("/w"); add("/w/file"); print("ready", flush=True)
while True:
    b = os.read(fd, 65536); i = 0
    while i < len(b):
        wd, m, c, n = struct.unpack_from("iIII", b, i); name = b[i+16:i+16+n].rstrip(b"\0").decode(); i += 16 + n
        both = "#%d" % cookies.setdefault(c, len(cookies)) if c else ""  # links the two halves of a move
        for k, v in N.items():
            if m & k: print(v + both, w.get(wd, "?") + ("/" + name if name else ""), flush=True)
        if m & 0x40000100 == 0x40000100: add(w[wd] + "/" + name)
'''
    p = subprocess.Popen(["docker", "run", "--rm", "--init", "--name", "e2e-files-watch", "-v", root + ":/w", PYTHON, "python", "-u", "-c", code], env=env, stdout=subprocess.PIPE, text=True)
    p.stdout.readline()
    os.set_blocking(p.stdout.fileno(), False)
    time.sleep(1)
    def after(cmd):
        subprocess.run(cmd, shell=True, cwd=root, check=True)
        time.sleep(.4)
        lines = [l for l in (p.stdout.read() or "").split("\n") if l]
        first = min([int(l.split("#")[1].split(" ")[0]) for l in lines if "#" in l], default=0)
        return [l.replace(f"#{first} ", "#1 ") for l in lines]
    check("watch: a new file", after("echo 1 > new"), ["CREATE /w/new", "MODIFY /w/new", "CLOSE_WRITE /w/new"])
    check("watch: written", after("echo 2 >> new"), ["MODIFY /w/new", "CLOSE_WRITE /w/new"])
    check("watch: its mode", after("chmod 600 new"), ["ATTRIB /w/new"])
    got = after("echo x > .t; mv .t file")
    check("watch: a file saved by replacing it", {"ATTRIB /w/file", "DELETE_SELF /w/file", "MODIFY /w/file"} <= set(got) or got)
    got = after("mkdir dir; sleep .3; echo 1 > dir/a")
    check("watch: in a new folder", got, ["CREATE /w/dir", "CREATE /w/dir/a", "MODIFY /w/dir/a", "CLOSE_WRITE /w/dir/a"])
    check("watch: a deleted file", after("rm new"), ["DELETE /w/new"])
    after("echo 1 > one; mkdir -p sub")
    check("watch: a moved file", after("mv one two"), ["MOVED_FROM#1 /w/one", "MOVED_TO#1 /w/two"])
    check("watch: moved into another folder", after("mv two sub/three"), ["MOVED_FROM#1 /w/two", "MOVED_TO#1 /w/sub/three"])
    check("watch: only its case changed", after("mv sub/three sub/THREE"), ["MOVED_FROM#1 /w/sub/three", "MOVED_TO#1 /w/sub/THREE"])
    check("watch: a moved folder", after("mv sub sub2"), ["MOVED_FROM#1 /w/sub", "MOVED_TO#1 /w/sub2", "MOVE_SELF /w/sub"])
    # As with Linux's own moves, whoever watches a folder watches it wherever it goes, and knows it by its first name.
    check("watch: written in the moved folder", after("echo 2 >> sub2/THREE"), ["MODIFY /w/sub/THREE", "CLOSE_WRITE /w/sub/THREE"])
    after("rm -r sub2")
    got = after("rm -r dir")
    check("watch: a deleted folder and what was in it", sorted(got), ["DELETE /w/dir", "DELETE /w/dir/a", "DELETE_SELF /w/dir"])
    docker("rm", "-f", "e2e-files-watch")

def alone():
    """Random reads and writes by a container, through several open files at once, compared with a model."""
    root = folder("alone")
    shutil.copy(os.path.join(os.path.dirname(os.path.abspath(__file__)), "e2e-mac-files-model.py"), base + "/model.py")
    got = docker("run", "--rm", "-v", root + ":/w", "-v", base + "/model.py:/model.py:ro", PYTHON, "python", "/model.py", "/w/x", str(min(seconds, 20)), str(seed)).stdout
    check("random reads and writes match a model", got.startswith("ok") or got)

def owners():
    """Files belong to whoever looks, as on Docker for Mac, until someone changes their owner. That's kept with the file."""
    root = folder("owners")
    write(root + "/f", "x")
    c = Inside('''
def do(cmd): return os.popen(cmd + " 2>&1").read().strip()
''', "--privileged", "-v", root + ":/w")
    check("a Mac file belongs to root for root", c("stat -c %u:%g /w/f"), "0:0")
    check("and to another user for that user", c("su nobody -s /bin/sh -c 'stat -c %u /w/f; echo y > /w/f && cat /w/f'"), "65534\ny")
    check("chown sticks", c("chown 70:70 /w/f; stat -c %u:%g /w/f"), "70:70")
    write(root + "/f", "edited"), time.sleep(.2)
    check("also after an edit on the Mac", c("stat -c %u:%g /w/f; cat /w/f"), "70:70\nedited")
    check("a chown of everything, as databases do", c("mkdir -p /w/d/e; touch /w/d/e/g; chown -R 999 /w/d; stat -c %u /w/d /w/d/e /w/d/e/g"), "999\n999\n999")
    check("the Mac's own owner stays", os.stat(root + "/f").st_uid, os.getuid())

    mac = lambda cmd: subprocess.run(cmd, shell=True, cwd=root, check=True)
    owner = lambda name: subprocess.run(["xattr", "-p", "dev.firdock.owner", f"{root}/{name}"], capture_output=True, text=True).stdout.strip()
    # Stored a moment later, or by sync. Then the VM can forget it, as when it stops.
    forget = "sync; echo 3 > /proc/sys/vm/drop_caches; "
    write(root + "/never", "x"), write(root + "/ro", "x"), os.chmod(root + "/ro", 0o444)
    c("chown 71:72 /w/ro; chgrp 73 /w/d; sync")
    check("the owner is kept with the file on the Mac", [owner(n) for n in ("f", "d", "d/e/g", "ro", "never")], ["70:70", "999:73", "999:0", "71:72", ""])
    check("a read-only file stays read-only", os.stat(root + "/ro").st_mode & 0o777, 0o444)
    look = "stat -c '%u:%g %a' "
    check("it's still there when the VM has forgotten it", c(forget + look + "/w/f /w/d /w/ro /w/never"), "70:70 644\n999:73 755\n71:72 444\n0:0 644")
    check("and holds for others", c("su nobody -s /bin/sh -c 'echo y >> /w/f || echo refused'").split("\n")[-1], "refused")
    mac("mkdir copies; mv f copies/moved; cp copies/moved copies/cp; cp -p copies/moved copies/cp-p; cp -c copies/moved copies/clone; cp -R d copies/folder; ditto d copies/ditto"), time.sleep(.4)
    check("it follows the file when it's moved or copied on the Mac", c(forget + "cd /w/copies; stat -c '%n %u' moved cp cp-p clone folder/e/g ditto/e/g").replace("\n", " "),
          "moved 70 cp 70 cp-p 70 clone 70 folder/e/g 999 ditto/e/g 999")
    mac("chmod 600 copies/moved"), time.sleep(.3)
    check("and stays after a chmod on the Mac", c(forget + look + "/w/copies/moved"), "70:70 600")
    check("a chmod in a container keeps it, too", c("chmod 1640 /w/copies/moved; " + forget + look + "/w/copies/moved; chmod 640 /w/copies/moved; " + forget + look + "/w/copies/moved"), "70:70 1640\n70:70 640")
    mac("xattr -d dev.firdock.owner copies/moved"), time.sleep(.3)
    check("taken off on the Mac, it's everyone's again", c(look + "/w/copies/moved").split(" ")[0], "0:0")
    check("containers neither see nor forge what's stored", c("apk add -q attr 2>/dev/null; cd /w/copies; getfattr -d -m - cp | grep -c firdock; setfattr -n dev.firdock.owner -v 0:0 cp 2>/dev/null || echo refused"), "0\nrefused")
    c("for n in plain forged; do cp $(readlink -f $(which python3)) /w/su-$n; done")
    mac("xattr -w dev.firdock.owner 0:0 su-forged; chmod 5755 su-forged; chmod 4755 su-plain"), time.sleep(.3)
    runs_as = lambda name: c(f"su nobody -s /bin/sh -c '/w/su-{name} -c \"import os; print(os.geteuid())\"'")
    check("a setuid program from the Mac makes nobody root, whoever it says it belongs to", [runs_as(n) for n in ("plain", "forged")], ["65534", "65534"])
    c.close()

docker("pull", "-q", PYTHON), docker("pull", "-q", "debian:stable-slim")
try:
    for part in (watchers, held, written, owners, alone, changes):
        print("==", part.__name__)
        part()
finally:
    shutil.rmtree(base, ignore_errors=True)
print(f"\npassed {passed}, failed {failed}")
sys.exit(failed > 0)
