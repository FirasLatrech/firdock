"""Runs in the VM of scripts/e2e-power-cut.sh.
  use SOCKET SECONDS CLIENTS SEED   uses Docker, and marks in the log of writes what it asks for and what is confirmed
  cut LOG POINTS WORKERS SEED       cuts the power at many points of that log, and looks at each disk this leaves
"""
import fcntl, glob, hashlib, http.client, io, json, os, queue, random, socket, struct, subprocess, sys, tarfile, threading, time

BLOCK = 4096


class Unix(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(60)
        self.sock.connect(self.host)


def api(sock, method, path, body=None):
    c = Unix("d")
    c.host = sock
    tar = isinstance(body, bytes)
    c.request(method, path, body if tar else json.dumps(body) if body else None, {"Content-Type": "application/x-tar" if tar else "application/json", "Host": "d"})
    r = c.getresponse()
    data = r.read()
    c.close()
    if r.status >= 400:
        raise RuntimeError(f"{method} {path}: {r.status} {data[:200]}")
    return data if data[:1] not in (b"{", b"[") else json.loads(data)


FILES = 6


def content(name, n):
    """What file n of a made up image holds: some small ones, and some that take many blocks."""
    return f"{name}/{n}\n".encode() * (10 if n % 2 else 40_000)


def image(name):
    """An image as `docker save` writes it, with one layer."""
    def tar(files):
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode="w") as t:
            for path, data in files:
                i = tarfile.TarInfo(path)
                i.size, i.mode = len(data), 0o755
                t.addfile(i, io.BytesIO(data))
        return out.getvalue()

    layer = tar((f"f{n}", content(name, n)) for n in range(FILES))
    config = json.dumps({"architecture": "arm64", "os": "linux", "config": {}, "history": [{}],
                         "rootfs": {"type": "layers", "diff_ids": ["sha256:" + hashlib.sha256(layer).hexdigest()]}}).encode()
    listed = json.dumps([{"Config": "config.json", "RepoTags": [name + ":latest"], "Layers": ["layer.tar"]}]).encode()
    return tar([("manifest.json", listed), ("config.json", config), ("layer.tar", layer)])


def mark(*words):
    """Everything on disk by now comes before this in the log. What dmsetup message does, without the wait."""
    text = struct.pack("<Q", 0) + b"mark " + ":".join(words).encode() + b"\0"
    size = 312 + len(text) + 8
    head = struct.pack("<3I7IQ", 4, 0, 0, size, 312, 0, 0, 0, 0, 0, 0) + b"wlog".ljust(128 + 129 + 7, b"\0")
    with open("/dev/mapper/control", "rb") as f:
        fcntl.ioctl(f, 3 << 30 | 312 << 16 | 0xFD << 8 | 14, bytearray((head + text).ljust(size, b"\0")))


def use(sock, seconds, clients, seed):
    end, done, failed = time.time() + float(seconds), [], []

    def client(n):
        r = random.Random(int(seed) * 100 + n)
        have = {"create": [], "volume": [], "network": []}

        def ask(what, name, method, path, body=None):
            mark("asked", what, name)
            api(sock, method, path, body)
            mark("confirmed", what, name)
            done.append(name)

        def pick(kind):
            return have[kind].pop(r.randrange(len(have[kind])))

        for k in range(10**9):
            if time.time() > end:
                return
            x, name = r.random(), f"s{seed}c{n}n{k}"
            if x < 0.05:
                ask("image", name, "POST", "/images/load?quiet=1", image(name))
            elif x < 0.12:
                # docker run --rm: whenever the power goes, Docker must have deleted this when it's back.
                mark("asked", "brief", name)
                made = api(sock, "POST", f"/containers/create?name={name}", {"Image": "alpine:3.23", "Cmd": ["true"], "HostConfig": {"AutoRemove": True}})
                end_of = threading.Thread(target=api, args=(sock, "POST", f"/containers/{made['Id']}/wait?condition=removed"))
                end_of.start()
                api(sock, "POST", f"/containers/{made['Id']}/start")
                end_of.join()
                mark("confirmed", "brief", name)
                done.append(name)
            elif x < 0.45:
                run = f"echo {name} > /f; echo {name} > /v/f; seq 20000 > /big"
                ask("create", name, "POST", f"/containers/create?name={name}", {
                    "Image": "alpine:3.23", "Cmd": ["sh", "-c", run], "Volumes": {"/v": {}}, "Labels": {"x": "y" * 200}})
                have["create"].append(name)
            elif x < 0.65 and have["create"]:
                name = r.choice(have["create"])
                api(sock, "POST", f"/containers/{name}/start")
                ask("run", name, "POST", f"/containers/{name}/wait")
            elif x < 0.8 and have["create"]:
                name = pick("create")
                ask("remove", name, "DELETE", f"/containers/{name}?v=1&force=1")
            elif 0.8 <= x < 0.88:
                ask("volume", name, "POST", "/volumes/create", {"Name": name})
                have["volume"].append(name)
            elif 0.88 <= x < 0.92 and have["volume"]:
                name = pick("volume")
                ask("volume-rm", name, "DELETE", f"/volumes/{name}")
            elif 0.92 <= x < 0.96:
                ask("network", name, "POST", "/networks/create", {"Name": name})
                have["network"].append(name)
            elif x >= 0.96 and have["network"]:
                name = pick("network")
                ask("network-rm", name, "DELETE", f"/networks/{name}")

    def guarded(n):
        try:
            client(n)
        except Exception as e:
            failed.append(repr(e))

    threads = [threading.Thread(target=guarded, args=(n,)) for n in range(int(clients))]
    [t.start() for t in threads]
    [t.join() for t in threads]
    synced = sync_files(sock, float(seconds) / 3)
    mark("end")
    print(f"Docker confirmed {len(done)} operations, and a container synced {synced} files")
    sys.exit(f"failed: {failed}" if failed or not synced else 0)


def sync_files(sock, seconds):
    """A program in a container that syncs what it writes, and says so without going through Docker."""
    told = "/run/power-cut-told"
    os.makedirs(told, exist_ok=True)
    run = "i=0; while :; do i=$((i+1)); echo data$i > /v/$i; sync /v/$i; echo $i > /t/new; mv /t/new /t/done; done"
    c = api(sock, "POST", "/containers/create?name=syncer", {
        "Image": "alpine:3.23", "Cmd": ["sh", "-c", run], "HostConfig": {"Binds": ["synced:/v", told + ":/t"]}})
    api(sock, "POST", f"/containers/{c['Id']}/start")
    end, last = time.time() + seconds, 0
    while time.time() < end:
        try:
            now = int(open(told + "/done").read())
        except (FileNotFoundError, ValueError):
            now = 0
        if now != last:
            mark("confirmed", "synced", str(now))
            last = now
        time.sleep(0.0005)
    api(sock, "DELETE", f"/containers/{c['Id']}?force=1")
    return last


def database_error(path):
    """Checks one of Docker's databases (bbolt): every page used once, keys in order, nothing in use is free."""
    d = open(path, "rb").read()
    if not d:
        return None
    metas = []
    for i in (0, 1):
        m = d[i * BLOCK + 16:i * BLOCK + 80]
        magic, version, size, _, root, _, free, high, tx, total = struct.unpack("<4I6Q", m)
        h = 0xCBF29CE484222325
        for c in m[:56]:
            h = (h ^ c) * 0x100000001B3 % 2**64
        if (magic, version, size, total) == (0xED0CDAED, 2, BLOCK, h):
            metas.append((tx, root, free, high))
    if not metas:
        return "has no valid first page"
    _, root, free, high = max(metas)
    used = set()

    def page(n):
        at = n * BLOCK
        own, flags, count, more = struct.unpack("<QHHI", d[at:at + 16])
        pages = set(range(n, n + more + 1))
        if own != n or n + more >= high or (n + more + 1) * BLOCK > len(d) or pages & used:
            raise ValueError(f"page {n} is wrong, or used twice")
        used.update(pages)
        return flags, count, d[at:at + (more + 1) * BLOCK]

    def leaf(b, count):
        last = None
        for i in range(count):
            at = 16 + i * 16
            flags, pos, klen, vlen = struct.unpack("<4I", b[at:at + 16])
            key, value = b[at + pos:at + pos + klen], b[at + pos + klen:at + pos + klen + vlen]
            if len(value) != vlen or (last is not None and key <= last):
                raise ValueError("a page is out of order, or cut off")
            last = key
            if flags & 1:
                bucket = struct.unpack("<Q", value[:8])[0]
                tree(bucket) if bucket else leaf(value[16:], struct.unpack("<H", value[26:28])[0])

    def tree(n):
        flags, count, b = page(n)
        if flags == 1:
            for i in range(count):
                tree(struct.unpack("<Q", b[24 + i * 16:32 + i * 16])[0])
        elif flags == 2:
            leaf(b, count)
        else:
            raise ValueError(f"page {n} is of kind {flags}")

    try:
        tree(root)
        if free != 2**64 - 1:
            busy = set(used)
            _, count, b = page(free)
            at, count = (24, struct.unpack("<Q", b[16:24])[0]) if count == 0xFFFF else (16, count)
            if busy & set(struct.unpack(f"<{count}Q", b[at:at + 8 * count])):
                return "has pages in use that are marked as free"
    except (ValueError, struct.error) as e:
        return str(e)


# Docker on the disk that's left, with a network and folders of its own.
ENGINE = """mount --make-rprivate /; mount -t proc proc /proc; mount --bind {d}/disk/docker /var/lib/docker; ip link set lo up
mount -t tmpfs t /run/docker; mount -t tmpfs t /run/containerd
containerd >{d}/containerd.log 2>&1 & c=$!
while ! [ -S /run/containerd/containerd.sock ] && kill -0 $c 2>/dev/null; do sleep .05; done
dockerd --config-file {d}/daemon.json --pidfile /run/containerd/docker.pid --containerd /run/containerd/containerd.sock \
    >{d}/dockerd.log 2>&1 & e=$!
read x; kill $e; wait $e; kill $c; wait $c; umount -l /var/lib/docker"""
FLUSH, FUA, DISCARD, MARK = 1, 2, 4, 8


def cut(path, points, workers, seed):
    points, r, began = int(points), random.Random(int(seed)), time.time()
    log = open(path, "rb", buffering=0)
    _, _, count, sector = struct.unpack("<QQQI", log.read(28))
    writes, marks, at = [], [], sector  # a write: where on the disk, bytes, flags, where in the log
    for _ in range(count):
        head = os.pread(log.fileno(), sector, at)
        to, size, flags, text = struct.unpack("<4Q", head[:32])
        if flags & MARK:
            marks.append((len(writes), head[32:32 + text].rstrip(b"\0").decode().split(":")))
        writes.append((to * sector, 0 if flags & MARK else size * sector, flags, at + sector))
        at += sector + (0 if flags & (DISCARD | MARK) else size * sector)
    asked = [i for i, m in marks if m[0] == "asked"]
    confirmed = [i for i, m in marks if m[0] == "confirmed"]
    end = max(i for i, m in marks if m[0] == "end")
    print(f"{len(writes)} writes and {sum(w[2] & FLUSH for w in writes)} flushes in the log")

    def write(disk, w, torn=False):
        to, size, flags, at = w
        if flags & DISCARD:
            if size and not torn:
                subprocess.run(["fallocate", "-p", "-o", str(to), "-l", str(size), disk.name], check=True)
            return
        step = BLOCK if torn else 1 << 20
        for o in range(0, size, step):
            if not torn or r.random() < 0.5:
                os.pwrite(disk.fileno(), os.pread(log.fileno(), min(step, size - o), at + o), to + o)

    def expected(point):
        there, gone, ran, touched, synced = set(), set(), set(), set(), 0
        for i, m in marks:
            if i >= point or m[0] == "end":
                continue
            if m[1] == "synced":
                synced = int(m[2])
                continue
            kind = {"volume": "volume", "volume-rm": "volume", "network": "network", "network-rm": "network", "image": "image"}.get(m[1], "container")
            thing = (kind, m[2])
            if m[1] in ("remove", "volume-rm", "network-rm", "brief"):
                there.discard(thing)
                ran.discard(m[2])
                touched.add(m[2])
                if m[0] == "confirmed" or m[1] == "brief":
                    gone.add(thing)
            elif m[0] == "confirmed":
                there.add(thing)
                if m[1] == "run":
                    ran.add(m[2])
        return there, gone, ran, touched, synced

    def look(d, disk, point, pick, errors):
        there, gone, ran, touched, synced = expected(point)
        sh = lambda c: subprocess.run(["sh", "-c", c], capture_output=True, text=True)
        os.makedirs(d + "/disk")
        loop = sh(f"losetup -f --show {disk}").stdout.strip()
        engine = None
        try:
            check = sh(f"e2fsck -fp {loop}")
            if check.returncode > 1:
                errors.append("e2fsck: " + check.stdout[-300:])
            if sh(f"mount -o noatime {loop} {d}/disk").returncode:
                errors.append("can't be mounted")
                return
            root = d + "/disk/docker/"
            for db in glob.glob(root + "containerd/daemon/*/*.db") + glob.glob(root + "network/files/*.db") + glob.glob(root + "*/*.db"):
                if e := database_error(db):
                    errors.append(f"{db[len(root):]} {e}")
            for n in range(1, synced + 1):
                file = f"{root}volumes/synced/_data/{n}"
                if not os.path.exists(file) or open(file).read() != f"data{n}\n":
                    errors.append(f"file {n} of {synced} that a container has synced is LOST")
            sock = d + "/docker.sock"
            json.dump({"hosts": ["unix://" + sock], "userland-proxy": False, "cgroup-parent": "/cut/" + os.path.basename(d),
                       "runtimes": {"crun": {"path": "/usr/bin/crun"}}}, open(d + "/daemon.json", "w"))
            engine = subprocess.Popen(["unshare", "-m", "-n", "-p", "-f", "--kill-child", "sh", "-c", ENGINE.replace("{d}", d)], stdin=subprocess.PIPE, stderr=subprocess.DEVNULL)
            for _ in range(1200):
                try:
                    found = {("container", c["Names"][0][1:]) for c in api(sock, "GET", "/containers/json?all=1")}
                    break
                except (OSError, RuntimeError):
                    time.sleep(0.05)
            else:
                errors.append("Docker doesn't start: " + open(d + "/dockerd.log").read()[-400:])
                return
            found |= {("volume", v["Name"]) for v in api(sock, "GET", "/volumes")["Volumes"] or []}
            found |= {("network", n["Name"]) for n in api(sock, "GET", "/networks")}
            found |= {("image", t.removesuffix(":latest")) for i in api(sock, "GET", "/images/json") for t in i["RepoTags"] or []}
            errors += [f"{kind} {name} was confirmed and is LOST" for kind, name in there - found]
            errors += [f"{kind} {name} was removed and is BACK" for kind, name in gone & found]
            for name in pick.sample(sorted(ran), min(3, len(ran))):
                for file, size in (("/f", len(name) + 1), ("/v/f", len(name) + 1), ("/big", 108894)):
                    tar = tarfile.open(fileobj=io.BytesIO(api(sock, "GET", f"/containers/{name}/archive?path={file}")))
                    if len(tar.extractfile(tar.getmembers()[0]).read().strip(b"\0")) != size:
                        errors.append(f"{file} of {name} is incomplete (never synced)")
            for name in pick.sample(images := sorted(n for kind, n in there & found if kind == "image"), min(4, len(images))):
                made = api(sock, "POST", "/containers/create", {"Image": name, "Cmd": ["none"]})["Id"]
                for n in range(FILES):
                    tar = tarfile.open(fileobj=io.BytesIO(api(sock, "GET", f"/containers/{made}/archive?path=/f{n}")))
                    if tar.extractfile(tar.getmembers()[0]).read() != content(name, n):
                        errors.append(f"file {n} of the image {name} is DAMAGED")
                api(sock, "DELETE", f"/containers/{made}?force=1")
            usable = sorted(n for kind, n in found if kind == "container" and n not in ("test", "syncer") and n not in touched)
            for name in pick.sample(usable, min(2, len(usable))):
                api(sock, "POST", f"/containers/{name}/start")
                if api(sock, "POST", f"/containers/{name}/wait")["StatusCode"]:
                    errors.append(f"{name} doesn't run any more")
                api(sock, "DELETE", f"/containers/{name}?v=1&force=1")
        finally:
            if engine:
                engine.communicate(b"\n")
            sh(f"umount {d}/disk || umount -l {d}/disk; losetup -d {loop}; rm -f {disk}")

    jobs, bad, unsynced = queue.Queue(int(workers)), [], []

    def worker():
        while job := jobs.get():
            errors = []
            try:
                look(*job, errors)
            except Exception as e:
                errors.append(repr(e))
            lost = [e for e in errors if "never synced" not in e]
            if lost:
                bad.append(job[2])
                print(f"at write {job[2]}: " + " | ".join(lost)[:600], flush=True)
            elif errors:
                unsynced.append(job[2])

    threads = [threading.Thread(target=worker) for _ in range(int(workers))]
    [t.start() for t in threads]
    # Half of the cuts come right after an answer, and leave nothing that wasn't flushed. The others come at any
    # moment, and leave a random part of that, down to parts of one write.
    half = min(points // 2, len(confirmed))
    cuts = [(i + 1, False) for i in r.sample(confirmed, half)] + [(r.randrange(asked[0], end), True) for _ in range(points - half)]
    base = "/run/power-cut"
    os.makedirs(base)
    master, upto = open(base + "/master", "wb+", buffering=0), 0
    master.truncate(int(open("/sys/block/vdb/size").read()) * 512)
    for n, (point, partly) in enumerate(sorted(cuts)):
        flushed = max((i for i in range(upto, point) if writes[i][2] & (FLUSH | MARK)), default=upto) if partly else point
        for w in writes[upto:flushed]:
            write(master, w)
        upto = max(upto, flushed)
        disk = f"{base}/{n}.img"
        subprocess.run(["cp", "--sparse=always", master.name, disk], check=True)
        with open(disk, "rb+", buffering=0) as f:
            for w in writes[upto:point]:
                write(f, w, torn=not w[2] & FUA)
        jobs.put((f"{base}/{n}", disk, point, random.Random(n)))
    [jobs.put(None) for _ in threads]
    [t.join() for t in threads]
    print(f"{len(cuts)} power cuts in {time.time() - began:.0f} s: {len(bad)} lost or damaged something Docker had confirmed")
    if unsynced:
        print(f"{len(unsynced)} had an incomplete file that its program never synced, which Linux doesn't promise to keep")
    sys.exit(1 if bad else 0)


{"use": use, "cut": cut}[sys.argv[1]](*sys.argv[2:])
