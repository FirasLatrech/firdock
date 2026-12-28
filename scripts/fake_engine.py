"""An engine that only pretends, to put the app into any state on demand: 50 of everything, none of it, slow
answers, errors, asleep. It answers what the app asks the daemon, Docker and BuildKit, and nothing else.

  e = Engine("/tmp/x")      # the app's FIRDOCK_HOME
  e.containers = [...]      # change what there is
  e.changed()               # and say so, as the daemon would
"""
import base64, json, math, os, socket, struct, threading, time


def varint(n):
    out = b""
    while True:
        b, n = n & 127, n >> 7
        out += bytes([b | 128 if n else b])
        if not n:
            return out


def number(field, n):
    return varint(field << 3) + varint(int(n))


def text(field, s):
    s = s.encode() if isinstance(s, str) else s
    return varint(field << 3 | 2) + varint(len(s)) + s


def pair(field, k, v):
    return text(field, text(1, k) + text(2, v))


def stamp(field, t):
    return text(field, number(1, int(t)) + number(2, int(t % 1 * 1e9)))


def frame(kind, flags, stream, body=b""):
    return struct.pack(">I", len(body))[1:] + bytes([kind, flags]) + struct.pack(">I", stream) + body


def record(id, name=None, started=0, took=None, steps=10, cached=0, error=None, details=None, attrs=(), warnings=0):
    """A build as BuildKit remembers it."""
    r = text(1, id) + b"".join(pair(3, k, v) for k, v in attrs)
    if name:
        r += text(4, text(1, "image") + pair(2, "name", f"docker.io/library/{name}"))
    r += stamp(6, started)
    if took is not None:
        r += (text(5, number(1, 2) + text(2, error)) if error else b"") + stamp(7, started + took) + number(15, cached) + number(16, steps) + number(17, steps)
    if details:
        r += text(18, text(2, details))
    return r + number(19, warnings)


def step(id, name, start=None, end=None, cached=False, error="", needs=()):
    v = text(1, id) + b"".join(text(2, n) for n in needs) + text(3, name) + (number(4, 1) if cached else b"")
    v += (stamp(5, start) if start else b"") + (stamp(6, end) if end else b"") + (text(7, error) if error else b"")
    return text(1, v)


def said(id, words, when=0):
    return text(3, text(1, id) + stamp(2, when) + number(3, 1) + text(4, words))


def failure(message, file, line):
    """What BuildKit keeps about where a build failed."""
    source = {"info": {"filename": "Dockerfile", "data": base64.b64encode(file.encode()).decode()}, "ranges": [{"start": {"line": line}, "end": {"line": line}}]}
    return number(1, 2) + text(2, message) + text(3, text(1, "github.com/moby/buildkit/errdefs.Source+json") + text(2, json.dumps(source)))


class Engine:
    def __init__(self, home):
        self.home = home
        os.makedirs(f"{home}/run", exist_ok=True)
        self.asleep, self.docker = False, True
        self.containers, self.images, self.volumes, self.networks, self.machines = [], [], [], [], []
        self.uses, self.totals, self.counted = {}, {}, time.time()
        self.builds, self.steps, self.blobs, self.cache = [], {}, {}, (0, 0)
        # Seconds to wait before answering, by the beginning of a question, and what to refuse with.
        self.slow, self.refuse = {}, {}
        self.old = False
        # The cluster as the daemon knows it, and what's in it, by its address in the API.
        self.k8s, self.objects = None, {}
        self.changes, self.asked = 1, []
        self.watchers, self.lock = [], threading.Lock()
        for name, serve in [("control.sock", self.control), ("docker.sock", self.http)]:
            path = f"{home}/run/{name}"
            if os.path.exists(path):
                os.unlink(path)
            s = socket.socket(socket.AF_UNIX)
            s.bind(path)
            s.listen(64)
            threading.Thread(target=self.accept, args=(s, serve), daemon=True).start()

    def accept(self, s, serve):
        while True:
            c, _ = s.accept()
            threading.Thread(target=self.quietly, args=(serve, c), daemon=True).start()

    def quietly(self, serve, c):
        try:
            serve(c)
        except (OSError, ValueError, IndexError):
            pass
        finally:
            c.close()

    def state(self):
        return json.dumps({"ip": "192.168.64.9", "asleep": self.asleep, "docker": self.docker and not self.asleep, "vm_pid": os.getpid(), "machines": self.machines, "boot": 1, "changes": self.changes, "images": 1, "volumes": 1, "networks": 1, "k8s": self.k8s}) + "\n"

    def changed(self):
        with self.lock:
            self.changes += 1
            for w in self.watchers[:]:
                try:
                    w.sendall(self.state().encode())
                except OSError:
                    self.watchers.remove(w)

    def wait(self, question):
        self.asked.append(question)
        time.sleep(max([s for k, s in self.slow.items() if question.startswith(k)], default=0))

    def control(self, c):
        q = b""
        while not q.endswith(b"\n"):
            d = c.recv(1)
            if not d:
                return
            q += d
        q = q.decode().strip()
        self.wait(q)
        if q == "state":
            c.sendall(self.state().encode())
        elif q == "containers":
            c.sendall(json.dumps(self.containers).encode())
        elif q == "lists":
            lists = {"containers": self.containers, "images": self.images, "volumes": {"Volumes": self.volumes}, "networks": self.networks}
            if self.old:
                del lists["networks"]
            c.sendall(json.dumps(lists).encode())
        elif q.startswith("usage") and not self.old and not self.asleep:
            c.sendall(json.dumps(self.usage(q[6:])).encode())
        elif q == "status":
            c.sendall(b"running 192.168.64.9\n")
        elif q == "agent":
            c.sendall(b"ok\n")
            self.agent(c)
        elif q == "watch":
            with self.lock:
                c.sendall(self.state().encode())
                self.watchers.append(c)
            while c.recv(64):
                pass

    def agent(self, c):
        """What the command line tool asks the VM. kubectl can only follow things."""
        ask = json.loads(c.makefile().readline())
        what = f"{ask['op']} {ask.get('do') or ask['argv'][2].split('?')[0]}"
        self.wait(what)
        why = next((w for k, w in self.refuse.items() if what.startswith(k)), None)
        if why or ask["op"] != "kubectl":
            return c.sendall(json.dumps({"error": why or "that isn't pretended"}).encode() + b"\n")
        events = [{"type": "ADDED", "object": o} for o in self.objects.get(what.split(" ")[1], [])]
        events.append({"type": "BOOKMARK", "object": {"metadata": {"annotations": {"k8s.io/initial-events-end": "true"}}}})
        lines = "".join(json.dumps(e) + "\n" for e in events).encode()
        c.sendall(b'{"ok": true}\n' + b"\1" + struct.pack(">I", len(lines)) + lines)
        while c.recv(4096):
            pass

    def usage(self, one):
        """Every container uses what `uses` says: CPU percent, memory, and bytes a second of disk and network."""
        with self.lock:
            now, passed = time.time(), time.time() - self.counted
            self.counted = now
            for i, (id, (cpu, _, disk, net)) in enumerate(self.uses.items()):
                # A little unsteady, as real ones are.
                sway = passed * (1 + 0.25 * math.sin(now / 3 + i))
                t = self.totals.setdefault(id, [0, 0, 0])
                t[0], t[1], t[2] = t[0] + cpu * 1e4 * sway, t[1] + disk * sway, t[2] + net * sway
        def group(id):
            cpu, disk, net = self.totals.get(id, (0, 0, 0))
            return {"cpu": int(cpu), "memory": self.uses.get(id, (0, 1 << 20))[1], "limit": None, "disk": [int(disk), int(disk / 3)], "net": [int(net), int(net / 2)]}
        wanted = lambda n: not one or n == one
        v = {"at": int(now % 1e6 * 1e6), "containers": {c["Id"]: group(c["Id"]) for c in self.containers if c["State"] == "running" and wanted(c["Id"])}, "machines": {m["name"]: group(m["name"]) for m in self.machines if m["state"] == "running" and wanted(m["name"])}}
        if not one:
            v.update(cpus=12, memory=8 << 30, net=group("net")["net"], engine=group("engine"), docker={**group("docker"), "cpu": sum(g["cpu"] for g in v["containers"].values()) + group("docker")["cpu"]})
        return v

    def http(self, c):
        head = b""
        while b"\r\n\r\n" not in head:
            d = c.recv(4096)
            if not d:
                return
            head += d
        method, path = head.split(b" ")[:2]
        method, path = method.decode(), path.decode()
        self.wait(f"{method} {path}")
        why = next((w for k, w in self.refuse.items() if f"{method} {path}".startswith(k)), None)
        if path.startswith("/grpc") and not why:
            c.sendall(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n")
            return self.grpc(c)
        body = {"message": why} if why else {}
        if path.startswith("/system/df"):
            body = {"BuildCacheUsage": {"TotalSize": self.cache[0], "Reclaimable": self.cache[1]}}
        elif path == "/networks" and not why:
            body = self.networks
        elif path.startswith("/containers/") and path.endswith("/json") and not why:
            id = path.split("/")[2]
            body = next(({**x, "NetworkSettings": {"Networks": {k: {**n, "DNSNames": x["_names"]} for k, n in x["NetworkSettings"]["Networks"].items()}}} for x in self.containers if x["Id"] == id), {})
        b = json.dumps(body).encode()
        c.sendall(f"HTTP/1.0 {'500 Error' if why else '200 OK'}\r\nContent-Length: {len(b)}\r\n\r\n".encode() + b)

    def grpc(self, c):
        read = lambda n: b"".join(iter(lambda: None, None)) if n == 0 else self.exactly(c, n)
        self.exactly(c, 24)
        c.sendall(frame(4, 0, 0))
        path = ask = b""
        while True:
            h = self.exactly(c, 9)
            body = read(int.from_bytes(h[:3], "big"))
            if h[3] == 1:
                at = body.index(b":path") + 5
                path = body[at + 1:at + 1 + body[at]]
            if h[3] == 0 and h[4] & 1:
                ask = body[5:]
                break
        self.wait(path.decode().rsplit("/", 1)[1])
        send = lambda m: [c.sendall(frame(0, 0, 1, (b"\0" + struct.pack(">I", len(m)) + m)[i:i + 16000])) for i in range(0, len(m) + 5, 16000)]
        c.sendall(frame(1, 4, 1, b"\x88"))
        status = b"0"
        if path.endswith(b"ListenBuildHistory"):
            for b in list(self.builds):
                send(number(1, 1) + text(2, b))
            if ask != number(3, 1):
                seen = list(self.builds)
                while True:
                    time.sleep(0.05)
                    for b in [b for b in self.builds if b not in seen]:
                        send(number(1, 1) + text(2, b))
                    seen = list(self.builds)
                    if self.asleep:
                        return
        elif path.endswith(b"Status"):
            id = ask[2:].decode()
            if id in self.steps:
                for m in self.steps[id]:
                    send(m)
                if any(b.startswith(text(1, id)) and stamp(7, 0)[:1] not in b for b in self.builds):
                    time.sleep(3600)
            else:
                status = b"5"
        elif path.endswith(b"Read"):
            send(text(2, self.blobs.get(ask[2:].decode(), b"")))
        c.sendall(frame(1, 5, 1, b"\0" + bytes([11]) + b"grpc-status" + bytes([len(status)]) + status))

    def exactly(self, c, n):
        b = b""
        while len(b) < n:
            d = c.recv(n - len(b))
            if not d:
                raise OSError
            b += d
        return b


def container(name, image="alpine:3.23", state="running", project=None, network="bridge", ip="", ports=(), status=None):
    id = (name.encode().hex() + "0" * 64)[:64]
    labels = {"com.docker.compose.project": project, "com.docker.compose.service": name} if project else {}
    full = f"{project}-{name}-1" if project else name
    networks = {network: {"NetworkID": network_id(network), "IPAddress": ip if state == "running" else "", "GlobalIPv6Address": ""}} if network != "host" else {}
    return {"Id": id, "Names": [f"/{full}"], "Image": image, "ImageID": f"sha256:{image}", "State": state, "Status": status or ("Up 5 minutes" if state == "running" else "Exited (0) 5 minutes ago"), "Labels": labels, "Mounts": [], "HostConfig": {"NetworkMode": network},
            "Ports": [{"PrivatePort": b, "Type": "tcp", **({"PublicPort": a, "IP": "127.0.0.1"} if a else {})} for a, b in ports], "NetworkSettings": {"Networks": networks}, "_names": [full, name, id[:12]]}


def pod(name, space="default", image="nginx:alpine", state=None, restarts=0, age=300, labels=None):
    """A pod that runs, unless `state` says something else."""
    at = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - age))
    status = {"name": "main", "ready": state is None, "restartCount": restarts, "state": state or {"running": {}}, "containerID": f"docker://{network_id(name)}"}
    return {"metadata": {"name": name, "namespace": space, "uid": f"{space}-{name}", "creationTimestamp": at, "labels": labels or {}}, "spec": {"containers": [{"name": "main", "image": image}]}, "status": {"phase": "Running", "podIP": "10.42.0.9", "containerStatuses": [status]}}


def network_id(name):
    return ((name.encode().hex() + "0" * 64)[:64])


def network(name, subnet=None, driver="bridge", project=None, internal=False):
    return {"Name": name, "Id": network_id(name), "Driver": driver, "Internal": internal, "Created": "2026-12-20T10:00:00Z", "IPAM": {"Config": [{"Subnet": subnet, "Gateway": subnet.rsplit(".", 1)[0] + ".1"}] if subnet else None}, "Labels": {"com.docker.compose.project": project} if project else {}}


BUILT_IN = [network("bridge", "172.17.0.0/16"), network("host", driver="host"), network("none", driver="null")]
